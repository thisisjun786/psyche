// SPDX-License-Identifier: AGPL-3.0-only
//! Redacts text before the model sees it: file content and exact secret values.
//! Masks hold no secret characters so a model writing them back cannot leak partial keys.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::sync::LazyLock;

use regex::{Captures, Match, Regex, bytes};
use serde_json::Value;

mod code;
mod jwt;
mod numbers;
mod streaming;
pub use streaming::{continues_line, discardable_prefix, undecided_start};

pub use numbers::luhn;

pub const SECRET: &str = "«redacted-secret»";

/// Replace each connected group of hidden values with one [`SECRET`].
pub fn exact(values: &[String], text: &str) -> String {
    replace_exact(values, text, Boundary::End)
}

/// Also hide a terminal prefix of a value containing at least four characters.
pub fn interrupted(values: &[String], text: &str) -> String {
    let boundary = text
        .char_indices()
        .rev()
        .nth(3)
        .map_or(Boundary::End, |(last, _)| Boundary::Cut(last));
    replace_exact(values, text, boundary)
}

enum Boundary {
    More,
    End,
    Cut(usize),
}

fn replace_exact(values: &[String], text: &str, boundary: Boundary) -> String {
    if values.is_empty() {
        return text.to_owned();
    }
    let pairs: Vec<(&str, &str)> = values.iter().map(|v| (v.as_str(), SECRET)).collect();
    let (out, _) = masked(&pairs, text.as_bytes(), boundary, &mut None);
    String::from_utf8(out).expect("whole UTF-8 values replaced in UTF-8 text leave UTF-8")
}

/// Removes control characters other than line ends and tabs so dropped bytes cannot split a secret before masking.
pub fn strip_dropped_controls(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
        .collect()
}

/// Masks `hidden` (longest first) then [`file_content`] in secret-file mode, before any card cut so no secret leaks at the cut.
pub fn card(text: &str, hidden: &[String]) -> String {
    file_content(&exact(hidden, text), true)
}

#[derive(Default)]
pub struct Exact {
    /// Longest value first so a value containing another is masked whole.
    values: Vec<(Vec<u8>, Vec<u8>)>,
    held: Vec<u8>,
    // Bytes already masked at the start of held. Zero still joins a touching match.
    covered: Option<usize>,
}

impl Exact {
    pub fn new<'a>(values: impl IntoIterator<Item = &'a str>) -> Self {
        let mask = SECRET.as_bytes();
        Self::labelled(values.into_iter().map(|v| (v.into(), mask.into())))
    }

    pub fn labelled(values: impl IntoIterator<Item = (Vec<u8>, Vec<u8>)>) -> Self {
        let mut values: Vec<_> = values.into_iter().filter(|(v, _)| !v.is_empty()).collect();
        values.sort_by_key(|(v, _)| Reverse(v.len()));
        Self {
            values,
            held: Vec::new(),
            covered: None,
        }
    }

    pub fn push(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(bytes);
        let (out, read) = masked(&self.values, &self.held, Boundary::More, &mut self.covered);
        self.held.drain(..read);
        out
    }

    pub fn held(&self) -> &[u8] {
        &self.held
    }
    pub fn end(&self) -> Vec<u8> {
        let mut covered = self.covered;
        masked(&self.values, &self.held, Boundary::End, &mut covered).0
    }
}

fn masked(
    values: &[(impl AsRef<[u8]>, impl AsRef<[u8]>)],
    text: &[u8],
    boundary: Boundary,
    covered: &mut Option<usize>,
) -> (Vec<u8>, usize) {
    let mut out = Vec::with_capacity(text.len());
    let mut at = 0;
    'scan: while at < text.len() {
        let rest = &text[at..];
        // Visit starts inside earlier matches too. The first label covers the
        // entire union, including any extensions discovered in later chunks.
        let mut span = None;
        for (val, mask) in values
            .iter()
            .map(|(v, m)| (v.as_ref(), m.as_ref()))
            .filter(|(v, _)| !v.is_empty())
        {
            let len = if rest.starts_with(val) {
                val.len()
            } else if val.starts_with(rest) {
                match boundary {
                    Boundary::More => break 'scan,
                    Boundary::Cut(last) if at <= last => rest.len(),
                    _ => continue,
                }
            } else {
                continue;
            };
            if span.is_none_or(|(n, _)| len > n) {
                span = Some((len, mask));
            }
        }
        if let Some((len, mask)) = span {
            if covered.is_none() {
                out.extend_from_slice(mask);
            }
            *covered = Some(covered.unwrap_or(0).max(len));
        }
        if covered.unwrap_or(0) == 0 {
            out.push(text[at]);
        }
        *covered = covered.and_then(|n| n.checked_sub(1));
        at += 1;
    }
    (out, at)
}

pub const KEY_MASK: &str = "[REDACTED PRIVATE KEY]";

/// Bounded label (`ENCRYPTED`, etc.) so a marker straddling two reads fits in `MARKER_BYTES`.
pub static KEY_MARKER: LazyLock<bytes::Regex> =
    LazyLock::new(|| bytes::Regex::new("-----(BEGIN|END)[A-Z ]{0,48}PRIVATE KEY-----").unwrap());

const MARKER_BYTES: usize = 10 + 48 + 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyLine {
    #[default]
    Clear,
    Inside,
    Closes,
}

/// Tracks private key blocks across chunked reads of a file; an unclosed BEGIN is not a block.
#[derive(Default)]
pub struct KeyBlocks {
    open: bool,
    line: KeyLine,
    tail: Vec<u8>,
}

impl KeyBlocks {
    pub fn read(&mut self, bytes: &[u8]) {
        let seen = self.tail.len();
        let joined;
        let text = if seen == 0 {
            bytes
        } else {
            joined = [self.tail.as_slice(), bytes].concat();
            &joined
        };
        for marker in KEY_MARKER.captures_iter(text) {
            // Skip markers that already ended inside `self.tail` on the prior read.
            if marker.get(0).unwrap().end() <= seen {
                continue;
            }
            if &marker[1] == b"BEGIN" {
                self.open = true;
                if self.line == KeyLine::Clear {
                    self.line = KeyLine::Inside;
                }
            } else if self.open {
                self.open = false;
                self.line = KeyLine::Closes;
            }
        }
        self.tail = text[text.len().saturating_sub(MARKER_BYTES - 1)..].to_vec();
    }

    pub fn end_line(&mut self) -> KeyLine {
        self.tail.clear();
        let next = if self.open {
            KeyLine::Inside
        } else {
            KeyLine::Clear
        };
        std::mem::replace(&mut self.line, next)
    }
}

enum KeySource {
    File,
    Fragment,
    Prose,
}

fn mask_key_blocks(text: &str, source: KeySource) -> String {
    let cut = matches!(source, KeySource::Fragment);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // When `cut`, line 0 may already be inside a block until a marker shows otherwise.
    let (mut open, mut leading) = (cut.then_some(0), cut);
    for at in 0..lines.len() {
        for marker in KEY_MARKER.captures_iter(lines[at].as_bytes()) {
            let begins = &marker[1] == b"BEGIN";
            match open {
                Some(from) if !begins => {
                    lines[from..=at].fill(KEY_MASK);
                    open = None;
                }
                Some(_) if leading => open = Some(at),
                None if begins => open = Some(at),
                _ => {}
            }
            leading = false;
        }
    }
    // A provider may stop mid-key. Only a full file scan can require
    // a closing marker before treating the block as sensitive.
    if !matches!(source, KeySource::File)
        && !leading
        && let Some(from) = open
    {
        lines[from..].fill(KEY_MASK);
    }
    lines.join("\n")
}

pub fn key_blocks(text: &str) -> String {
    mask_key_blocks(text, KeySource::File)
}
pub fn cut_key_blocks(text: &str) -> String {
    mask_key_blocks(text, KeySource::Fragment)
}

const A10: &str = "[A-Za-z0-9]{10,}";
const A30: &str = "[A-Za-z0-9]{30,}";
const W10: &str = "[A-Za-z0-9_-]{10,}";
const U10: &str = "[A-Za-z0-9_]{10,}";
const D10: &str = "[A-Za-z0-9_.-]{10,}";

#[rustfmt::skip]
const PREFIX_GROUPS: &[(&str, &str)] = &[
    // Ends on a non-dot character and never spans "..", so sentence punctuation stays.
    ("sk-", r"[A-Za-z0-9_-](?:\.?[A-Za-z0-9_-]){9,}"),
    ("ctx7sk- fal_ bb_live_ SG. pypi- glpat- gloas- gldt- glcbt- glptt- glft- glimt- glagent- glsoat- glffct- glwt- GR1348941", W10),
    ("ghp_ gho_ ghu_ ghs_ ghr_ pplx- fc- sk_live_ sk_test_ rk_live_ hf_ r8_ npm_ dop_v1_ doo_v1_ tvly- exa_ gsk_ syt_ retaindb_ hsk- mem0_ brv_ ntn_", A10),
    ("github_pat_ sk_", U10),
    ("xapp-", r"\d+-[A-Za-z0-9-]{10,}"),
    ("xox", "[baprs]-[A-Za-z0-9-]{10,}"),
    ("AIza", "[A-Za-z0-9_-]{30,}"),
    ("gAAAA", "[A-Za-z0-9_=-]{20,}"),
    ("AKIA", "[A-Z0-9]{16}"),
    // Opaque body without "_" or "-" separates a key from `am_example_identifier`.
    ("am_", "(?:org_)?[A-Za-z0-9]{20,}"),
    ("xai- fw- fw_ fpk_", A30),
    ("glrt- glrtr-", D10),
    ("pk-lf-", "[A-Za-z0-9-]{8,}"),
];

/// Prefixes that are looked for last, as [`masked_last`] says: in `ASIA…:secret` a field's rule hides both parts, and a
/// mask on the first would leave it the second.
#[rustfmt::skip]
const LATE_PREFIX_GROUPS: &[(&str, &str)] = &[
    ("rk_test_ whsec_", A10),
    // With its second part, which [`masked_last`] adds to a key that stands by itself.
    ("SG.", r"[A-Za-z0-9_-]{10,}(?:\.[A-Za-z0-9_-]{20,})?"),
    ("ASIA", "[A-Z0-9]{16}"),
    // Capitals head names too (`GITHUB_PAT_FOR_RELEASES`), so only the length of a real key counts.
    ("GHP_ GHO_ GHU_ GHS_ GHR_", "[A-Za-z0-9]{36,}"),
    ("GITHUB_PAT_", "[A-Za-z0-9_]{36,}"),
];

/// Length of a complete replacement at the start of already masked text.
/// A caller must not treat arbitrary text between guillemets as a mask.
pub fn marker_len(text: &str) -> usize {
    for marker in [SECRET, KEY_MASK] {
        if text.starts_with(marker) {
            return marker.len();
        }
    }
    let Some(rest) = text.strip_prefix("«redacted:") else {
        return 0;
    };
    for &PrefixRule { prefix, .. } in &PREFIX.rules {
        if rest
            .strip_prefix(prefix)
            .is_some_and(|tail| tail.starts_with("…»"))
        {
            return "«redacted:…»".len() + prefix.len();
        }
    }
    0
}

fn token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'
}

struct PrefixRule {
    prefix: &'static str,
    body_idx: usize,
    late: bool,
    can_be_name: bool,
}

struct PrefixMatcher {
    starts: Box<[[u8; 128]; 128]>,
    buckets: Vec<Vec<usize>>,
    rules: Vec<PrefixRule>,
    bodies: Vec<Regex>,
}

/// Indexes literal prefixes by their first two ASCII bytes so text without any candidate pair
/// skips regex matching (the combined alternation triggers false-positive fallbacks on `a`/`b`).
static PREFIX: LazyLock<PrefixMatcher> = LazyLock::new(|| {
    let mut starts = Box::new([[0u8; 128]; 128]);
    let mut buckets: Vec<Vec<usize>> = Vec::new();
    let mut rules = Vec::new();
    let mut bodies = Vec::new();
    let groups = PREFIX_GROUPS.iter().map(|group| (group, false));
    let late_groups = LATE_PREFIX_GROUPS.iter().map(|group| (group, true));
    // The late rules first, so that the late pass reads a prefix of both lists by its longer body.
    for (&(group, body), late) in late_groups.chain(groups) {
        let body_idx = bodies.len();
        bodies.push(Regex::new(&format!(r"\A{body}")).unwrap());
        for prefix in group.split_ascii_whitespace() {
            let pb = prefix.as_bytes();
            assert!(prefix.is_ascii() && pb.len() >= 2);
            let slot = &mut starts[pb[0] as usize][pb[1] as usize];
            if *slot == 0 {
                buckets.push(Vec::new());
                *slot = u8::try_from(buckets.len()).expect("prefix bucket count fits in u8");
            }
            let rule_idx = rules.len();
            rules.push(PrefixRule {
                prefix,
                body_idx,
                late,
                can_be_name: has_part(NAME_PREFIXES, prefix),
            });
            buckets[usize::from(*slot - 1)].push(rule_idx);
        }
    }
    PrefixMatcher {
        starts,
        buckets,
        rules,
        bodies,
    }
});

static PATTERNS: LazyLock<Vec<(Regex, String)>> = LazyLock::new(|| {
    let hdr = "x-api-key|x-goog-api-key|api-key|apikey|x-api-token|x-auth-token|x-access-token";
    let hdr_pat = format!(r#"(?i)((?:{hdr})\s*:\s*"?)(?:[^\s"\\]|\\[^\srnt])+"#);
    // Groups forbid whitespace/quotes where matching across lines or closing quotes would break syntax.
    let specs: &[(&str, &str)] = &[
        (
            r"(?i)((?:postgres(?:ql)?|mysql|mongodb(?:\+srv)?|redis|amqp)://[^:\s]+:)[^@\s]+(@)",
            "${1}***${2}",
        ),
        (
            r"(?i)((?:https?|wss?|git|ssh|ftp|ftps|sftp)://)(?P<userinfo>[^\s:@/]{8,})(@\S+)",
            "${1}{S}${3}",
        ),
        (
            r#"(?i)((?:Proxy-)?Authorization["']?\s*:\s*["']?)([A-Za-z][\w.+-]*\s+)?[^\s"']+"#,
            "${1}${2}{S}",
        ),
        (&hdr_pat, "${1}{S}"),
    ];
    specs
        .iter()
        .map(|(p, m)| (Regex::new(p).unwrap(), m.replace("{S}", SECRET)))
        .collect()
});

static BOT_TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"((?:bot)?\d{8,}):([-A-Za-z0-9_]{30,})").unwrap());

/// Keeps Telegram's numeric bot id while masking the secret after the colon. A key the core joins from its own ids
/// (`<run>:<claim>:<digest>`) has the same form when a UUID ends in eight digits, and stays.
fn bot_tokens(text: &str) -> Cow<'_, str> {
    BOT_TOKEN.replace_all(text, |c: &Captures| {
        let id_end = c.get(1).unwrap().end();
        if ends_in_uuid(&text[..id_end]) && (is_uuid(&c[2]) || is_digest(&c[2])) {
            c[0].to_owned()
        } else {
            format!("{}:{SECRET}", &c[1])
        }
    })
}

fn ends_in_uuid(text: &str) -> bool {
    let Some((before, id)) = text
        .len()
        .checked_sub(36)
        .and_then(|at| text.split_at_checked(at))
    else {
        return false;
    };
    is_uuid(id) && !before.chars().next_back().is_some_and(token_char)
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::try_parse(text).is_ok()
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^((?:\d+\|)?[ \t]*(?:export[ \t]+)?([A-Za-z_][A-Za-z0-9_]*)=)([^\n]*)")
        .unwrap()
});

/// Names that mean a secret whatever the value after them: `pw: 0000` is one.
const SECRET_NAMES: &str = "APIKEY PASSWORD PASSWD PW PIN TOKEN PASSCODE";
/// Names of a short-lived sign-in code. A booking's `confirmation code` is work text, so it is not one.
const CODE_NAMES: &str = "OTP TOTP HOTP";
/// A word before `CODE` that makes it a sign-in code (`verification_code`, `mfaCode`, `one-time code`).
const CODE_OWNERS: &str = "OTP TOTP VERIFICATION VERIFY SECURITY AUTH AUTHENTICATION LOGIN SIGNIN ACCESS MFA 2FA TFA TWOFACTOR PIN ONETIME";
/// Names that also head plain text (`Pass: 12`, `The key: simplicity`), so the value must look like a secret too.
const HINT_NAMES: &str = "KEY SECRET PASS AUTH CREDENTIAL CREDENTIALS";
/// A word before a hint name that says what it unlocks, which makes the whole name a secret one (`client_secret`, `db_pass`).
const NAME_OWNERS: &str =
    "API CLIENT APP AWS ACCESS PRIVATE AUTH SIGNING ENCRYPTION MASTER JWT DB SMTP ADMIN ROOT";
/// Password names mask a path too; other names keep one (`SSH_AUTH_SOCK=/run/agent.sock`).
const PASSWORD_PARTS: &str = "PASSWORD PASSWD PASS PW";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Label {
    Secret,
    Hint,
    /// A sign-in code: masked when the value holds a digit, so `otp: enabled` and `인증번호 6자리` stay.
    Code,
}

// Match the original name so dots, extra prefixes and mixed separators never
// turn a credential into a cursor. The value still goes through every scanner.
fn pagination_token(name: &str) -> bool {
    static PAGINATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i-u)\A(?:(?:page|cursor|continuation|scroll|pagination|resume|sync)[_-]?token|",
            r"(?:next|prev|previous)(?:pagetoken|_page_token|-page-token))\z"
        ))
        .unwrap()
    });
    PAGINATION.is_match(name)
}

/// Check exact names first, then all words for shell assignments or the last pair for fields.
fn label(name: &str, words: &[String], whole_name: bool) -> Option<Label> {
    if pagination_token(name) {
        return None;
    }
    if ["bearer", "jwt", "pat"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
    {
        return Some(Label::Secret);
    }
    let from = if whole_name { 0 } else { words.len() - 1 };
    let has = |set: &str| words[from..].iter().any(|w| has_part(set, w));
    let owned = words[from.saturating_sub(1)..]
        .windows(2)
        .any(|p| has_part(HINT_NAMES, &p[1]) && has_part(NAME_OWNERS, &p[0]));
    if has(SECRET_NAMES) || owned {
        Some(Label::Secret)
    } else if code_name(words) {
        Some(Label::Code)
    } else if has(HINT_NAMES) {
        Some(Label::Hint)
    } else {
        None
    }
}

/// Whether `words` (upper case) end in a sign-in code's name.
fn code_name(words: &[String]) -> bool {
    let Some((last, before)) = words.split_last() else {
        return false;
    };
    let owner =
        |n: usize| before.len() >= n && has_part(CODE_OWNERS, &before[before.len() - n..].concat());
    has_part(CODE_NAMES, last) || (last == "CODE" && (owner(1) || owner(2)))
}

fn convicts(label: Label, value: &str) -> bool {
    match label {
        Label::Secret => true,
        Label::Hint => looks_secret(value),
        Label::Code => value.chars().count() >= 4 && value.chars().any(|c| c.is_ascii_digit()),
    }
}

/// A value a hint label cannot vouch for must look random: a word, a country code or a count is not a secret.
fn looks_secret(value: &str) -> bool {
    let (mut letters, mut digits, mut flips, mut lower) = (false, false, 0, false);
    for ch in value.chars() {
        letters |= ch.is_alphabetic();
        digits |= ch.is_ascii_digit();
        flips += usize::from(lower && ch.is_uppercase());
        lower = ch.is_lowercase();
    }
    let len = value.chars().count();
    // Random base62 with no digit still flips case often; a camel-cased word flips once or twice.
    (len >= 8 && letters && digits) || (len >= 16 && flips >= 3)
}
const FIELD_NAME: &str = r"[A-Za-z_][A-Za-z0-9_.\-]*";
/// A field name in quotes that holds Korean.
const KOREAN_NAME: &str = r"[A-Za-z0-9_. \-\p{Hangul}]*\p{Hangul}[A-Za-z0-9_.\-]*";
/// Any tag or anchor may introduce a quoted scalar.
const YAML_MARK: &str = r"(?:[&!][A-Za-z0-9_./!-]*|!<[^\s<>]*>)";

// Without quotes, only a built-in scalar tag identifies a value. An anchor
// also needs a line ending, since a Rust borrow can look like an anchor.
const SCALAR_TAG: &str = r"!!(?:str|bool|int|float|null|binary|timestamp)";
static YAML_SCALAR: LazyLock<Regex> = LazyLock::new(|| {
    let anchor = r"&[A-Za-z0-9_.-]+";
    let marks = format!(r"{SCALAR_TAG}(?:[ \t]+{anchor})?|{anchor}(?:[ \t]+{SCALAR_TAG})?");
    let name = format!(r#"["']?(?P<name>{FIELD_NAME}|{KOREAN_NAME})["']?"#);
    let word = r#"[^=!&*#\s,;|"'{}\[\]][^\s,;|"'{}\[\]]*"#;
    Regex::new(&format!(
        r"(?m)^(?:\d+\|)?[ \t]*(?:-[ \t]+)?{name}[ \t]*:[ \t]+(?P<marks>{marks})[ \t]+(?P<value>{word})(?:[ \t]*\r?$|(?P<more>[ \t,;]))"
    )).unwrap()
});

/// A field with its value in quotes: the pattern of a closed value, and of one no quote closes before the text ends.
struct Quoted {
    /// The quote around the value.
    quote: char,
    closed: Regex,
    open: Regex,
    /// A name without quotes before a colon, as in YAML: sentences and code hold it too, so [`plain_value`] judges it.
    plain: bool,
    /// The value stands in other quotes than its name. In code such a quote can also close a text: `'"token":' + t`.
    mixed: bool,
}

static FIELD_PATTERNS: LazyLock<(Vec<Quoted>, Regex)> = LazyLock::new(|| {
    let f = FIELD_NAME;
    let bare = format!(
        r"{f}|\p{{Hangul}}*(?:{KOREAN_PASSWORD}|{KOREAN_SECRET})|{KOREAN_CODE}|{KOREAN_HINT}"
    );
    // The next line can begin with its number, as in `13|`.
    let plain = format!(
        r"(?P<name>{bare})[ \t]*:(?:(?:[ \t]*{YAML_MARK}){{0,2}}[ \t]*\r?\n(?:\d+\|)?)?[ \t]*(?:{YAML_MARK}[ \t]+){{0,2}}"
    );
    let after =
        format!(r"\s*:(?:(?:\s*{YAML_MARK}){{0,2}}\s*\n\d+\|)?\s*(?:{YAML_MARK}\s+){{0,2}}");
    let double = format!(r#""(?P<name>{f}|{KOREAN_NAME})"{after}"#);
    let single = format!(r"'(?P<name>{f}|{KOREAN_NAME})'{after}");
    let quoted = [
        (double.clone(), '"', false, false),
        (single.clone(), '\'', false, false),
        (format!(r"(?P<name>{bare})\s*=\s*"), '"', false, false),
        (format!(r"(?P<name>{bare})\s*=\s*"), '\'', false, false),
        (plain.clone(), '"', true, false),
        (plain, '\'', true, false),
        (double, '\'', false, true),
        (single, '"', false, true),
    ];
    let colon = format!(r#"(?im)(?P<name>{f})\s*:\s*(?P<value>[^\s,;&|"']+)[ \t]*\r?(?:$|[,;&])"#);
    let quoted = quoted.into_iter().map(|(field, q, plain, mixed)| Quoted {
        quote: q,
        plain,
        mixed,
        closed: Regex::new(&format!(r"(?i){field}{q}(?P<value>(?:\\.|[^{q}\\])*){q}")).unwrap(),
        open: Regex::new(&format!(
            r"(?i){field}{q}(?P<value>(?s:\\.|[^{q}\\])*\\?)\z"
        ))
        .unwrap(),
    });
    (quoted.collect(), Regex::new(&colon).unwrap())
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    Conservative,
    Model,
}

/// Mask model output, source code and tool arguments. Ambiguous numbers
/// and hints need supporting context, including inside decoded JSON.
pub fn model_content(text: &str) -> String {
    content(text, false, Tier::Model)
}

/// Text shared by the journal, previews and model requests. Secret files
/// also use the wider shell assignment policy (e.g. rc files).
pub fn file_content(text: &str, secret_file: bool) -> String {
    content(text, secret_file, Tier::Conservative)
}

fn content(text: &str, secret_file: bool, tier: Tier) -> String {
    let mut source = Cow::Borrowed(text);
    if source.contains('\0') {
        source = Cow::Owned(source.replace('\0', ""));
    }
    if source.contains("-----BEGIN") {
        source = Cow::Owned(mask_key_blocks(&source, KeySource::Prose));
    }
    let mut text = unjoined(&source, secret_file, tier);
    if text.contains("://") {
        text = url_credentials_for(&text, tier);
    }
    let text = masked_last(inline_credentials(text, tier));
    let text = json_fields(&text, tier);
    // Inspect decoded fields as well as the original spelling. Keep the
    // original bytes, including whitespace, whenever nothing changed.
    if text.trim_start().starts_with(['{', '['])
        && let Ok(value) = serde_json::from_str::<Value>(&text)
    {
        let masked = tier.json(&value);
        if masked != value {
            return masked.to_string();
        }
    }
    numbers::mask(&text, tier)
}

static JSON_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:\{|,)\s*("(?:[^"\\]|\\.)*")\s*:\s*"#).unwrap());

// Diagnostics often wrap a JSON object in prose. Inspect fields in
// source order, before decoding a map could discard a duplicate key. Keep
// unaffected whitespace and escapes verbatim, including in signed items.
fn json_fields(text: &str, tier: Tier) -> Cow<'_, str> {
    if !text.contains('{') || !text.contains(':') {
        return Cow::Borrowed(text);
    }
    let mut result = String::new();
    let mut copied = 0;
    let decoded = tier.decoded();
    let protected = protected_positions(text);
    for caps in JSON_KEY.captures_iter(text) {
        let start = caps.get(0).unwrap().end();
        let rest = &text[start..];
        if start < copied
            || !rest.starts_with(|c: char| matches!(c, '"' | '[' | '{') || c.is_ascii_digit())
        {
            continue;
        }
        let Ok(name) = serde_json::from_str::<String>(&caps[1]) else {
            continue;
        };
        let mut fields = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
        let Some(Ok(value)) = fields.next() else {
            continue;
        };
        let value = match value {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Array(_) | Value::Object(_) => {
                let wrapped = Value::Object([(name.clone(), value)].into_iter().collect());
                let masked = tier.json(&wrapped);
                if masked != wrapped {
                    result.push_str(&text[copied..start]);
                    result.push_str(&masked[&name].to_string());
                    copied = start + fields.byte_offset();
                }
                continue;
            }
            _ => continue,
        };
        if numbers::named(&name, &value, tier)
            || encoded_cursor_secret(&name, &value)
            || (Field::of(&name).is_some_and(|field| field.hides(&value))
                && (!package_version(&name, &value) || protected(start)))
            || (rest[..fields.byte_offset()].contains('\\') && decoded(&value) != value)
        {
            result.push_str(&text[copied..start]);
            result.push('"');
            result.push_str(SECRET);
            result.push('"');
            copied = start + fields.byte_offset();
        }
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    result.push_str(&text[copied..]);
    Cow::Owned(result)
}

/// The rules that every caller runs last: a mask inside a longer secret would hide that one from the other rules and leave
/// its rest readable.
fn masked_last(text: String) -> String {
    let text = match bearer_tokens(&text) {
        Cow::Owned(masked) => masked,
        Cow::Borrowed(_) => text,
    };
    let text = match prefixed(&text, true) {
        Cow::Owned(masked) => masked,
        Cow::Borrowed(_) => text,
    };
    let text = match SENDGRID_REST.replace_all(&text, "$1") {
        Cow::Owned(masked) => masked,
        Cow::Borrowed(_) => text,
    };
    // The tagged word may itself introduce a code, bearer token or field.
    // Mask those values before replacing the word that identifies them.
    if text.contains(['!', '&'])
        && let Cow::Owned(masked) = mask_fields(&text, &YAML_SCALAR, Tier::Conservative)
    {
        return masked;
    }
    text
}

/// The second part of a SendGrid key behind the mask of its first.
static SENDGRID_REST: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(«redacted:SG\.…»)\.[A-Za-z0-9_-]{20,}").unwrap());

/// Masks the token after `Bearer` outside of a header too. Text can go on there as well (`bearer authentication`), so what
/// reads as names stays.
fn bearer_tokens(text: &str) -> Cow<'_, str> {
    static BEARER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?-u:\b)(bearer[ \t]+)([A-Za-z0-9._~+/=-]{19,}[A-Za-z0-9_~+/=-])").unwrap()
    });
    BEARER.replace_all(text, |c: &Captures| {
        if reads_as_name(&c[2]) {
            c[0].to_owned()
        } else {
            format!("{}{SECRET}", &c[1])
        }
    })
}

/// [`file_content`] without [`masked_last`].
fn unjoined(text: &str, secret_file: bool, tier: Tier) -> String {
    let tokens = jwt::mask(text);
    let mut text = prefixed(&tokens, false);
    for (pattern, mask) in PATTERNS.iter() {
        let replacement = PatternMask {
            text: &text,
            tier,
            mask,
        };
        if let Cow::Owned(next) = pattern.replace_all(&text, replacement) {
            text = Cow::Owned(next);
        }
    }
    if let Cow::Owned(next) = bot_tokens(&text) {
        text = Cow::Owned(next);
    }
    // Before the line-start pass so a form starting with a secret name keeps the later pairs.
    if let Cow::Owned(next) = secret_fields(&text, tier) {
        text = Cow::Owned(next);
    }
    if secret_file
        && let Cow::Owned(next) = ASSIGNMENT.replace_all(&text, |c: &Captures| {
            format!("{}{}", &c[1], assigned(&c[2], &c[3]))
        })
    {
        text = Cow::Owned(next);
    }
    text.into_owned()
}

fn secret_fields(text: &str, tier: Tier) -> Cow<'_, str> {
    let (quoted, colon) = &*FIELD_PATTERNS;
    let mut out = quoted_fields(text, quoted, tier);
    if let Cow::Owned(next) = form_fields(&out) {
        out = Cow::Owned(next);
    }
    let fields = mask_fields(&out, colon, tier);
    if let Cow::Owned(next) = korean_labels(&fields, tier, &out) {
        out = Cow::Owned(next);
    } else if let Cow::Owned(next) = fields {
        out = Cow::Owned(next);
    }
    if let Cow::Owned(next) = code_phrases(&out) {
        out = Cow::Owned(next);
    }
    out
}

/// A sign-in code's name of words apart (`verification code`), which a field name cannot hold, then `:`, `=` or `is`.
/// Its word bounds are ASCII ones: a Unicode `\b` makes a text with any letter beyond ASCII search tens of times
/// slower, and the name and value are ASCII anyway.
static CODE_PHRASE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?-u:\b)(?P<name>(?:[A-Za-z0-9]+[ \t-]){1,3}code)(?:\s*[:=：]\s*|\s+is\s+)["'“‘]?(?P<value>[A-Za-z0-9-]+)(?-u:\b)"#,
    )
    .unwrap()
});

fn code_phrases(text: &str) -> Cow<'_, str> {
    CODE_PHRASE.replace_all(text, |caps: &Captures| {
        let whole = caps.get(0).unwrap();
        let words: Vec<String> = caps["name"]
            .split([' ', '\t', '-'])
            .filter(|w| !w.is_empty())
            .map(str::to_ascii_uppercase)
            .collect();
        let value = caps.name("value").unwrap();
        if !(code_name(&words) && convicts(Label::Code, value.as_str())) {
            return whole.as_str().to_owned();
        }
        let (start, end) = (value.start() - whole.start(), value.end() - whole.start());
        let w = whole.as_str();
        format!("{}{SECRET}{}", &w[..start], &w[end..])
    })
}

// A leading Hangul syllable is allowed before the password words (`임시비밀번호`) but not before the bare `키`, which ends `스키`.
// 토큰 is a hint: in Korean AI talk it also counts model tokens (`토큰 3000개`).
const KOREAN_PASSWORD: &str = r"비밀\s?번호|비번|암호|패스워드";
const KOREAN_SECRET: &str =
    r"패스코드|(?:핀|pin)\s?(?:번호|코드)|api\s?키|(?:^|[^\p{Hangul}])(?:개인|액세스|인증)\s?키";
const KOREAN_HINT: &str = r"토큰|비밀\s?키|시크릿(?:\s?키)?|(?:^|[^\p{Hangul}])(?:키|자격\s?증명)";
// A sign-in code; a booking's 확인번호 and a card payment's 승인번호 are work text. ASCII bound as in CODE_PHRASE.
const KOREAN_CODE: &str = r"인증\s?(?:번호|코드)|보안\s?코드|(?:^|[^\p{Hangul}])로그인\s?코드|일회용\s?(?:번호|코드)|(?-u:\b)otp(?:\s?(?:번호|코드))?";

static KOREAN_LABEL: LazyLock<Regex> = LazyLock::new(|| {
    // The value is an ASCII run so a particle after it (`hunter2야`) stays outside.
    Regex::new(&format!(
        r#"(?i)(?P<name>{KOREAN_PASSWORD}|{KOREAN_SECRET}|{KOREAN_CODE}|{KOREAN_HINT})(?:은|는|이|가)?(?:\s*(?P<sep>[:=：])\s*|\s+)(?P<quote>["'“‘])?(?P<value>[^\s\p{{Hangul}},;&|"'”’]+)"#
    ))
    .unwrap()
});

/// Masks the value after a Korean password, PIN or key label; the English labels go through [`FIELD_PATTERNS`].
fn korean_labels<'a>(text: &'a str, tier: Tier, source: &str) -> Cow<'a, str> {
    let protected = protected_in(text, source);
    KOREAN_LABEL.replace_all(text, |caps: &Captures| {
        let whole = caps.get(0).unwrap();
        let value = caps.name("value").unwrap();
        let val = value.as_str().trim_end_matches(['.', '!', '?']);
        let name = &caps["name"];
        let Some(field) = Field::of(name) else {
            return whole.as_str().to_owned();
        };
        let assigned = caps.name("sep").is_some();
        if name == "otp"
            && assigned
            && let Some(quote) = caps.name("quote")
            && matches!(quote.as_str(), "'" | "\"")
            && text[value.end()..].starts_with(quote.as_str())
            && quoted_package_version(text, caps.name("name").unwrap(), value, &protected)
        {
            return whole.as_str().to_owned();
        }
        // A space alone can introduce a parenthesis or a term like "개인 키 PEM 파일".
        let prose = !assigned
            && name.ends_with('키')
            && caps.name("quote").is_none()
            && (val.chars().all(|c| !c.is_alphanumeric())
                || (val.bytes().all(|b| b.is_ascii_uppercase())
                    && text[value.end()..]
                        .trim_start_matches([' ', '\t'])
                        .starts_with(|c: char| ('가'..='힣').contains(&c))));
        let identifier = caps.name("quote").is_some()
            && caps.name("sep").is_some_and(|sep| sep.as_str() == ":")
            && readable_key(in_english(name).unwrap_or(name), val);
        if prose
            || identifier
            || yaml_tag(text, value)
            || clock(val)
            || (!assigned && !tier.supports(field.label, val))
            || !masks(Some(field.label), val, assigned && field.password)
        {
            return whole.as_str().to_owned();
        }
        let (start, end) = (
            value.start() - whole.start(),
            value.start() + val.len() - whole.start(),
        );
        format!(
            "{}{SECRET}{}",
            &whole.as_str()[..start],
            &whole.as_str()[end..]
        )
    })
}

fn form_fields(text: &str) -> Cow<'_, str> {
    if !text.contains('&') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let (mut copy_from, mut i) = (0, 0);
    while i < bytes.len() {
        let can_start = i == 0 || matches!(bytes[i - 1], b'&' | b'\n' | b'\r' | b'|');
        if can_start
            && form_bound(text, i)
            && let Some((end, masked)) = form_run(text, i)
        {
            if masked != text[i..end] {
                let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                buf.push_str(&text[copy_from..i]);
                buf.push_str(&masked);
                copy_from = end;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    match out {
        None => Cow::Borrowed(text),
        Some(mut buf) => {
            buf.push_str(&text[copy_from..]);
            Cow::Owned(buf)
        }
    }
}

fn form_run(text: &str, at: usize) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let first = form_pair(text, at)?;
    if bytes.get(first) != Some(&b'&') || form_pair(text, first + 1).is_none() {
        return None;
    }
    let (mut out, mut i) = (String::new(), at);
    while let Some(end) = form_pair(text, i) {
        let (name, val) = text[i..end].split_once('=').unwrap();
        out.push_str(name);
        out.push('=');
        let masked = if conceal(name, val, false) {
            SECRET
        } else {
            val
        };
        out.push_str(masked);
        i = end;
        if bytes.get(i) != Some(&b'&') || form_pair(text, i + 1).is_none() {
            return Some((i, out));
        }
        out.push('&');
        i += 1;
    }
    Some((i, out))
}

fn form_bound(text: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let bytes = text.as_bytes();
    match bytes[i - 1] {
        b'&' if i < 2 || bytes[i - 2] != b'\\' => true,
        b'\n' | b'\r' => true,
        // Scan only digits touching this bar so long lines of bars stay O(n).
        b'|' => {
            let mut at = i - 1;
            while at > 0 && bytes[at - 1].is_ascii_digit() {
                at -= 1;
            }
            at < i - 1 && (at == 0 || matches!(bytes[at - 1], b'\n' | b'\r'))
        }
        _ => false,
    }
}

fn form_pair(text: &str, at: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let name_byte = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.');
    let mut i = at;
    while i < bytes.len() && name_byte(bytes[i]) {
        i += 1;
    }
    if i == at || bytes.get(i) != Some(&b'=') {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' if matches!(bytes.get(j + 1), Some(b'&' | b'"' | b'\'')) => j += 2,
            b'&' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' => return Some(j),
            _ => j += 1,
        }
    }
    Some(bytes.len())
}

/// Masks the values of quoted fields. A value may hold line ends, but one cut before its end quote takes the quote that
/// opens the next field for it. Where the two cannot be told apart, the text is read both ways and what either reading
/// finds is masked. The end quote of a value can be taken for an opening one too, so what stands after it is read again.
fn quoted_fields<'a>(text: &'a str, patterns: &[Quoted], tier: Tier) -> Cow<'a, str> {
    let mut found = Vec::new();
    let protected = protected_positions(text);
    if tier == Tier::Model {
        code::literals(text, &mut found, &protected);
    }
    // The later JSON pass can no longer see an opening brace replaced by
    // a colon mask. Check escaped names here while offsets still match.
    if text.contains('\\') && text.contains('{') {
        for caps in JSON_KEY.captures_iter(text) {
            let start = caps.get(0).unwrap().end();
            if !caps[1].contains('\\') || !text[start..].starts_with('"') || !protected(start) {
                continue;
            }
            let mut strings =
                serde_json::Deserializer::from_str(&text[start..]).into_iter::<String>();
            if let Ok(name) = serde_json::from_str::<String>(&caps[1])
                && let Some(Ok(value)) = strings.next()
                && package_version(&name, &value)
                && conceal(&name, &value, false)
            {
                found.push((start + 1, start + strings.byte_offset() - 1));
            }
        }
    }
    let mut again = false;
    for (cut, inside) in [(false, false), (true, false), (false, true), (true, true)] {
        if inside && !again {
            break;
        }
        // Only a value over several lines can be cut.
        if cut && !text.contains('\n') {
            continue;
        }
        let mut read = Cow::Borrowed(text);
        for pattern in patterns {
            // Without this, each pattern searches a long text to its end several times.
            if !read.contains(pattern.quote) {
                continue;
            }
            let values = quoted_values(&read, pattern, tier, cut, inside, &mut again, &protected);
            if values.is_empty() {
                continue;
            }
            // The next pattern sees no name inside a value found here, and every place stays the same.
            let mut bytes = read.into_owned().into_bytes();
            for &(start, end) in &values {
                bytes[start..end].fill(b'*');
            }
            read = Cow::Owned(String::from_utf8(bytes).expect("whole values are replaced"));
            found.extend(values);
        }
    }
    if found.is_empty() {
        return Cow::Borrowed(text);
    }
    found.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end) in found {
        if start >= at {
            out.push_str(&text[at..start]);
            out.push_str(SECRET);
        }
        at = at.max(end);
    }
    out.push_str(&text[at..]);
    Cow::Owned(out)
}

/// Where the secret values of quoted fields stand. `cut` takes a value over several lines for one cut at a line end when
/// its end quote can also open a value. A value that ends in `=` can be the text before the next field, which sets `again`;
/// `inside` then looks for fields within the values that are not masked.
fn quoted_values(
    text: &str,
    pattern: &Quoted,
    tier: Tier,
    cut: bool,
    inside: bool,
    again: &mut bool,
    protected: &impl Fn(usize) -> bool,
) -> Vec<(usize, usize)> {
    let (mut found, mut at) = (Vec::new(), 0);
    while let Some(caps) = pattern.closed.captures_at(text, at) {
        let value = caps.name("value").unwrap();
        let name = caps.name("name").unwrap();
        // What a colon follows on the line below a name is a field of its own.
        if !pattern.plain
            && text[name.end()..value.start()].contains('\n')
            && text[value.end() + 1..]
                .trim_start_matches([' ', '\t'])
                .starts_with(':')
        {
            at = value.start() - 1;
            continue;
        }
        if pattern.mixed && between(value.as_str()) && closes_pair(text, value.start() - 1) {
            at = value.start();
            continue;
        }
        let mut end = value.end();
        at = caps.get(0).unwrap().end();
        if let Some(line_end) = value.as_str().rfind('\n') {
            let line_end = value.start() + line_end;
            if opens_field(&text[line_end + 1..], end - line_end - 1)
                || (pattern.plain && ends_in_name(&text[line_end + 1..end]))
                || (cut && opens_value(text, end))
            {
                at = line_end;
                end = value.start() + text[value.start()..line_end].trim_end_matches('\r').len();
            }
        }
        *again |= value.as_str().trim_end().ends_with('=');
        // Stored text has no later JSON pass. Keep ambiguous escapes private.
        let escaped_cursor = value.as_str().contains('\\')
            && pagination_token(name.as_str())
            && serde_json::from_str::<String>(&text[value.start() - 1..=value.end()])
                .ok()
                .is_none_or(|decoded| {
                    encoded_cursor_secret(name.as_str(), &decoded)
                        || tier.decoded()(&decoded) != decoded
                });
        if escaped_cursor
            || protected_cursor(name, value.as_str(), protected)
            || conceal(name.as_str(), &text[value.start()..end], pattern.plain)
                && !(end == value.end()
                    && (quoted_package_version(text, name, value, protected)
                        || (tier == Tier::Model && code::quoted(text, name, value))))
                && !(inside && between(value.as_str()))
                && (!pattern.plain || plain_value(text, name, value.start(), end))
        {
            found.push((value.start(), end));
        } else if inside || pattern.plain {
            at = value.start();
        }
    }
    if inside {
        return found;
    }
    if let Some(caps) = pattern.open.captures(text) {
        let (name, value) = (&caps["name"], caps.name("value").unwrap());
        // Text after the cut value is not told from it, so a name that needs a likely value is judged by its line.
        let line = value.as_str().lines().next().unwrap_or("");
        let judged = if line.is_empty() {
            value.as_str()
        } else {
            line
        };
        let from = caps.name("name").unwrap();
        if !closes(text, value.start() - 1, at)
            && (conceal(name, judged, pattern.plain)
                || protected_cursor(from, judged, protected)
                || (value.as_str().contains('\\') && pagination_token(name)))
            && (!pattern.plain
                || plain_value(text, from, value.start(), value.start() + judged.len()))
        {
            found.push((value.start(), text.len()));
        }
    }
    found
}

/// Whether `text`, from one quote to the next, stands between two quoted texts and is no value: it begins with a space, a
/// closing sign, a quote mark or a sign that joins texts, as in `"token="+value`, or it ends in the sign it begins with.
fn between(text: &str) -> bool {
    let joins = |c: char| !c.is_alphanumeric() && text.len() > 1 && text.ends_with(c);
    text.starts_with(|c: char| c.is_whitespace() || ")]}>,;/<\\`'\"+.".contains(c) || joins(c))
}

/// Whether the last quote of `text`, at `at`, closes a text and opens none: it ends a value read up to `read`, it is the
/// second of a pair on its line, another quote mark follows, as in `grep '"token":"' app.log`, or after `name=` a space
/// or a closing sign, as in `grep "TOKEN=" .env`. A quote right before a word opens one all the same.
fn closes(text: &str, at: usize, read: usize) -> bool {
    let after = &text[at + 1..];
    if after.starts_with(char::is_alphanumeric) {
        return false;
    }
    let ends = |c: char| c.is_whitespace() || ")]}>,;/<\\".contains(c);
    if after.starts_with(['`', '\'', '"'])
        || (text[..at].trim_end().ends_with('=') && after.starts_with(ends))
    {
        return true;
    }
    at < read || second_of_pair(&text.as_bytes()[..=at])
}

/// Whether the quote at the end of `text` follows an odd number of the same quotes on its line. An apostrophe in a word
/// is none.
fn second_of_pair(text: &[u8]) -> bool {
    let (&quote, before) = text.split_last().expect("ends in a quote");
    let line = &before[before
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |end| end + 1)..];
    let word = |i: usize| line.get(i).is_some_and(u8::is_ascii_alphanumeric);
    let quotes = (0..line.len()).filter(|&i| {
        let escaped = i > 0 && line[i - 1] == b'\\';
        let apostrophe = quote == b'\'' && i > 0 && word(i - 1) && word(i + 1);
        line[i] == quote && !escaped && !apostrophe
    });
    quotes.count() % 2 == 1
}

/// [`second_of_pair`] for the quote at `at`. Looks back a bounded way, so a long line of fields stays O(n).
fn closes_pair(text: &str, at: usize) -> bool {
    second_of_pair(&text.as_bytes()[at.saturating_sub(1024)..=at])
}

/// Whether the text in quotes from `start` to `end` is the value of the plain name at `name`. A field ends after its
/// value: at the line's end, a comment, a closing sign or the next field. Before other text the value must look like a
/// secret, or be a password that holds a digit or ends its sentence. After a word of a sentence, or where the quote can
/// close a text of code, a value also holds no space and is no text between two quoted ones. Only a password can hold
/// words or letters beyond ASCII: `appToken: "App token"` is a label.
fn plain_value(text: &str, name: Match, start: usize, end: usize) -> bool {
    const KOREAN: &str = r"[A-Za-z0-9_.\-]*\p{Hangul}[A-Za-z0-9_.\-\p{Hangul}]*";
    static AFTER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?i)\A(?:[ \t]*(?:\r?\n|\r?\z|[,;&)\]}}"'`\\]|#|//)|[ \t]+(?:{FIELD_NAME}|{KOREAN}|one[ -]time[ -]code)[ \t]*[:=])"#
        ))
        .unwrap()
    });
    let value = &text[start..end];
    // A cut value can run on into other lines, so its first line tells what it is.
    let first = value.trim_start().lines().next().unwrap_or("");
    let spaced = first.trim_end().contains(char::is_whitespace);
    let sentence = || {
        let blank = [' ', '\t'];
        let before = text[..name.start()].trim_end_matches(blank);
        // The number of a line, as `cat -n` shows it, is no word.
        let line = before
            .trim_end_matches(|c: char| c.is_ascii_digit())
            .trim_end_matches(blank);
        before.ends_with(char::is_alphanumeric) && !(line.is_empty() || line.ends_with('\n'))
    };
    if (spaced || between(value)) && (sentence() || closes_pair(text, start - 1)) {
        return false;
    }
    let called = in_english(name.as_str()).unwrap_or(name.as_str());
    if (spaced || !first.is_ascii()) && !named(called, "PASSWORD PASSWD PASS PW PASSCODE") {
        return false;
    }
    if readable_key(called, value) {
        return false;
    }
    let after = text[end..].trim_start_matches(['"', '\'']);
    if text[name.end()..start].contains('\n') && !next_line(text, name.start(), start - 1, after) {
        return false;
    }
    let password = named(called, "PASSWORD PASSWD PASS PW PASSCODE PIN");
    let ends = after.starts_with(['.', '!', '?', '<', '*'])
        || value.contains(|c: char| c.is_ascii_digit());
    AFTER.is_match(after)
        || two_word_field(after)
        || (!spaced && (looks_secret(value) || (password && ends)))
}

// Two ordinary words before a colon can be prose ("error code: 401").
// In either language, look for a quoted value, an ID or a known label.
fn two_word_field(after: &str) -> bool {
    static TWO_WORDS: LazyLock<Regex> = LazyLock::new(|| {
        let word = r"[A-Za-z0-9_.\-\p{Hangul}]+";
        Regex::new(&format!(
            r"\A[ \t]+(({word})[ \t]+({word}))[ \t]*[:=][ \t]*"
        ))
        .unwrap()
    });
    TWO_WORDS.captures(after).is_some_and(|c| {
        after[c[0].len()..].starts_with(['"', '\''])
            || c[3].eq_ignore_ascii_case("id")
            || in_english(&c[1]).is_some()
            || Field::of(&format!("{}_{}", &c[2], &c[3])).is_some()
    })
}

/// Whether the quote at `quote` opens the value of the name at `name` on the line before, as in YAML: the name stands alone
/// on its line, the value stands deeper, and it is no name of its own, which a colon in `after` would follow.
fn next_line(text: &str, name: usize, quote: usize, after: &str) -> bool {
    let before = |at: usize| {
        let line = &text[text[..at].rfind('\n').map_or(0, |end| end + 1)..at];
        let unnumbered = line.trim_start_matches(|c: char| c.is_ascii_digit());
        unnumbered.strip_prefix('|').unwrap_or(line)
    };
    let blanks = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let field = before(name);
    field.trim_matches([' ', '\t', '-']).is_empty()
        && blanks(before(quote)) > blanks(field)
        && !after.trim_start_matches([' ', '\t']).starts_with(':')
}

/// Whether `value` is a name of something under a field called key, as in `request_key: "open-1"` or `key: "toolName"`:
/// words and short numbers. A name with another secret word in it, as `secret_key`, holds none.
fn readable_key(name: &str, value: &str) -> bool {
    static NAMES: LazyLock<Regex> = LazyLock::new(|| {
        let part = r"(?:[A-Za-z]+\d{0,2}|\d{1,6}[A-Za-z]?)";
        Regex::new(&format!(r"\A(?:[A-Za-z]+|{part}(?:[-_:.]{part})+)\z")).unwrap()
    });
    let words = name_words(name);
    let secret = |w: &String| has_part(SECRET_NAMES, w) || has_part(HINT_NAMES, w);
    if !named(name, "KEY")
        || label(name, &words, false) != Some(Label::Hint)
        || words[..words.len() - 1].iter().any(secret)
    {
        return false;
    }
    NAMES.is_match(value)
        && value.len() >= 4 * (case_flips(value) + 1)
        && value
            .split(|c: char| !c.is_ascii_lowercase())
            .any(|w| w.len() >= 3)
}

/// How often `text` goes from a small to a capital letter. Random letters do so every few letters, words do not.
fn case_flips(text: &str) -> usize {
    text.as_bytes()
        .windows(2)
        .filter(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
        .count()
}

/// Whether `line` ends in what stands before a value: a plain field name alone, or a label of [`korean_labels`] or
/// [`code_phrases`]. A quote after it opens a value.
fn ends_in_name(line: &str) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"(?i)\A(?:(?:\d+\|)?[ \t{{\[(,-]*{FIELD_NAME}[ \t]*:|.*(?:{KOREAN_PASSWORD}|{KOREAN_SECRET}|{KOREAN_CODE}|{KOREAN_HINT})(?:은|는|이|가)?[ \t]*[:=：]?|.*[a-z0-9][ \t-]code(?:[ \t]*[:=：]|[ \t]+is))[ \t]*\z"
        ))
        .unwrap()
    });
    NAME.is_match(line)
}

/// Whether the quote at `at` of `line` opens the first field name of the line, as in `{"name":`.
fn opens_field(line: &str, at: usize) -> bool {
    static FIELD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"\A(?:\d+\|)?[ \t{{\[(,]*(?:"(?:{FIELD_NAME}|{KOREAN_NAME})"|'(?:{FIELD_NAME}|{KOREAN_NAME})')\s*:"#
        ))
        .unwrap()
    });
    let lead = line[..at].trim_start_matches(|c: char| c.is_ascii_digit() || c == '|');
    lead.chars().all(|c| " \t{[(,".contains(c)) && FIELD.is_match(line)
}

/// Whether the quote at `at` can open a value or a field name: right before a name with its end quote and a colon, or
/// after a space or a sign that leads to a value and right before text.
fn opens_value(text: &str, at: usize) -> bool {
    static NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r#"\A(?:{FIELD_NAME}|{KOREAN_NAME})["']\s*:"#)).unwrap()
    });
    if NAME.is_match(&text[at + 1..]) {
        return true;
    }
    let before = text[..at].chars().next_back();
    let after = text[at + 1..].chars().next();
    before.is_none_or(|c| c.is_whitespace() || "{[(,:=".contains(c))
        && after.is_some_and(|c| !c.is_whitespace())
}

// A tag is not itself the value, even when the next character is an
// anchor (normally a field separator) or the stream ends at the tag.
fn yaml_tag(text: &str, value: Match) -> bool {
    static BUILTIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"\A{SCALAR_TAG}\z")).unwrap());
    static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)\A[ \t]+(?:&[A-Za-z0-9_.-]+[ \t]+)?(?:["']|[A-Za-z0-9_./-]+(?:[ \t]*\r?$|[ \t]+#))"#)
            .unwrap()
    });
    value.as_str().starts_with('!')
        && text[..value.start()].trim_end().ends_with(':')
        && (BUILTIN.is_match(value.as_str()) || REFERENCE.is_match(&text[value.end()..]))
}

fn mask_fields<'a>(text: &'a str, pattern: &Regex, tier: Tier) -> Cow<'a, str> {
    let protected = protected_positions(text);
    pattern.replace_all(text, |caps: &Captures| {
        let whole = caps.get(0).unwrap();
        let value = caps.name("value").unwrap();
        let (mut val, mut end) = (value.as_str(), value.end());
        if template(&text[value.start()..])
            || yaml_tag(text, value)
            || caps.name("marks").is_some_and(|m| {
                matches!(m.as_str(), "&mut" | "&dyn")
                    || (m.as_str().contains('&') && caps.name("more").is_some())
            })
        {
            return whole.as_str().to_owned();
        }
        // A Korean particle stays outside a tagged value, as it does for
        // an ordinary label. A word entirely in Hangul stays readable.
        if caps.name("marks").is_some()
            && let Some(at) = val.find(|c: char| ('가'..='힣').contains(&c))
            && Field::of(&caps["name"]).is_some_and(|field| field.korean)
        {
            val = &val[..at];
            end = value.start() + at;
        }
        // Sentence punctuation at the end stays outside the value.
        if matches!(val.as_bytes().last(), Some(b'.' | b'!' | b'?')) {
            val = &val[..val.len() - 1];
            end -= 1;
        }
        // An earlier key rule can already have replaced the first part of
        // a pair. A leading marker does not make the rest of a scalar safe.
        let name = &caps["name"];
        let partial = caps.name("marks").is_some()
            && (1..val.len()).contains(&marker_len(val))
            && Field::of(name).is_some();
        let private_cursor = encoded_cursor_secret(name, val)
            || protected_cursor(caps.name("name").unwrap(), val, &protected);
        if !partial
            && !private_cursor
            && (clock(val)
                || !Field::of(name).is_some_and(|field| {
                    field.hides(val)
                        && (caps.name("assign").is_some() || tier.supports(field.label, val))
                        && !(tier == Tier::Model
                            && code::reference(text, caps.name("name").unwrap(), value.start()))
                }))
        {
            return whole.as_str().to_owned();
        }
        let (start, end) = (value.start() - whole.start(), end - whole.start());
        let w = whole.as_str();
        format!("{}{SECRET}{}", &w[..start], &w[end..])
    })
}

// The shell and inline scanners normally stop at the first space.
// Validate the full template before allowing a fragment such as "${{".
fn template(text: &str) -> bool {
    text.starts_with("${{")
        && text.find("}}").is_some_and(|i| {
            variable(&text[..i + 2])
                && text[i + 2..]
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || ",;)]}\"'".contains(c))
        })
}

static VARIABLE: LazyLock<Regex> = LazyLock::new(|| {
    let id = r"[A-Za-z_][A-Za-z_0-9]*";
    Regex::new(&format!(
        r"\A\$(?:{id}(?:(?:->|/\.?|:){id})*|\{{(?:{id}(?:\.{id})*|[0-9])(?::-)?\}}|\{{\{{\s*{id}(?:\.{id})*\s*\}}\}}|[0-9@]|\({id}(?:[ \t]+[-./A-Za-z_0-9]+)*\)?)"
    ))
    .unwrap()
});

fn variable(value: &str) -> bool {
    VARIABLE.find(value).is_some_and(|m| m.end() == value.len())
}

fn is_safe_value(value: &str, password: bool) -> bool {
    value.is_empty()
        || (value.starts_with('$')
            && (variable(value) || value.strip_suffix(')').is_some_and(variable)))
        || value.starts_with("«redacted")
        || value == "***"
        || (value.starts_with(['/', '~']) && !password)
}

fn has_part(set: &str, word: &str) -> bool {
    set.split_ascii_whitespace().any(|p| p == word)
}

fn masks(label: Option<Label>, value: &str, password: bool) -> bool {
    label.is_some_and(|l| !is_safe_value(value, password) && convicts(l, value))
}

fn conceal(name: &str, value: &str, reject_clock: bool) -> bool {
    encoded_cursor_secret(name, value)
        || Field::of(name).is_some_and(|field| field.hides(value))
            && !(reject_clock && clock(value))
}

// A cursor name cannot override the secret container around it.
fn protected_cursor(name: Match, value: &str, protected: &impl Fn(usize) -> bool) -> bool {
    pagination_token(name.as_str()) && protected(name.start()) && !is_safe_value(value, false)
}

// Both literal and escaped field names need the same ancestor check.
fn protected_positions(text: &str) -> impl Fn(usize) -> bool + '_ {
    protected_in(text, text)
}

fn protected_in<'a>(text: &'a str, source: &'a str) -> impl Fn(usize) -> bool + 'a {
    let groups = std::cell::LazyCell::new(|| {
        let mut examples = Vec::new();
        let (sections, _) = secret_sections(text, source, &mut examples);
        [sections, secret_containers(text, &examples)]
    });
    move |at| {
        groups.iter().any(|spans| {
            let i = spans.partition_point(|span| span.end <= at);
            spans.get(i).is_some_and(|span| span.start <= at)
        })
    }
}

fn container_key() -> String {
    format!(r#""(?:[^"\\]|\\.)*"|'(?:[^'\\\r\n]|\\.)*'|'?(?:{FIELD_NAME}|{KOREAN_NAME})'?"#)
}

fn secret_key(key: &str) -> bool {
    if key.starts_with('"') {
        // An unknown escape cannot establish that the section is safe.
        return match serde_json::from_str::<String>(key) {
            Ok(name) => Field::of(&name.replace('\0', "")).is_some(),
            Err(_) => true,
        };
    }
    // Single-quoted and template keys admit non-JSON escapes. Keep
    // ambiguous owners private in both ordinary and indexed properties.
    if key.starts_with(['\'', '`']) && key.contains('\\') {
        return true;
    }
    Field::of(key.trim_matches(['\'', '`'])).is_some()
}

// A TOML path can introduce a secret at any level, including an inline
// table or multiline string below a non-secret leaf name.
fn secret_path(path: &str) -> bool {
    // Keep compound code labels such as verification.code recognizable too.
    Field::of(path).is_some() || path.split('.').any(|key| secret_key(key.trim()))
}

#[derive(Clone, Copy, PartialEq)]
struct Indent {
    chars: usize,
    columns: usize,
}

impl Indent {
    fn of(prefix: &str) -> Self {
        let mut columns = 0;
        for c in prefix.chars() {
            columns += if c == '\t' { 8 - columns % 8 } else { 1 };
        }
        Self {
            chars: prefix.chars().count(),
            columns,
        }
    }

    // Mixed whitespace in pasted logs is ambiguous. Keep protection if
    // either character counts or expanded tabs indicate a child.
    fn deeper_than(self, parent: Self) -> bool {
        self.chars > parent.chars || self.columns > parent.columns
    }
}

fn toml_path() -> String {
    let part = format!(r#"(?:"(?:[^"\\]|\\.)*"|'[^'\r\n]*'|[A-Za-z0-9_-]+|{KOREAN_NAME})"#);
    format!(r"{part}(?:[ \t]*\.[ \t]*{part})*")
}

// Tags and anchors describe a YAML key. Only its name determines secrecy.
fn yaml_key() -> String {
    format!(r"(?:{YAML_MARK}[ \t]+){{0,2}}({})", container_key())
}

// YAML children and block scalars end at a dedent. A TOML header inside
// a multiline string is data and must not end the enclosing secret.
fn secret_sections(
    text: &str,
    source: &str,
    examples: &mut Vec<std::ops::Range<usize>>,
) -> (Vec<std::ops::Range<usize>>, bool) {
    enum Awaiting {
        Name(Indent),
        Colon(Indent),
    }
    static EXPLICIT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"^{}(?:\s+#.*)?$", yaml_key())).unwrap());
    static MAPPING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(?:{}\s*)?:(?:\s+{YAML_MARK}){{0,2}}(?:\s+([|>])[1-9+-]{{0,2}})?(?:\s+#.*)?$",
            yaml_key()
        ))
        .unwrap()
    });
    static TABLE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\[\[?(.+?)\]\]?(?:\s*#.*)?$").unwrap());
    static MULTILINE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r#"^({})\s*=\s*("""|''')"#, toml_path())).unwrap());
    let mut delimiter = None;
    let mut public_string = None;
    let mut spans = Vec::new();
    let mut table = false;
    let mut mapping = None;
    let mut explicit = None;
    let mut scalar = None;
    let mut end = 0;
    // The colon pass can mask a folded scalar indicator but never changes
    // line breaks. Parse the original lines and index the current spelling.
    for (raw, current) in source.split_inclusive('\n').zip(text.split_inclusive('\n')) {
        let start = end;
        end += current.len();
        let line = raw
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .strip_prefix('|')
            .unwrap_or(raw);
        let line = line.trim_end();
        let body = line.trim_start();
        // Inspect examples inside a public string, but never carry their
        // section state past the end of the surrounding literal.
        if let Some((quote, opening)) = public_string
            && multiline_end(body, quote).is_some()
        {
            // Only the literal is example text. Another field can start
            // after the closing quotes on the same line.
            if let Some(close) = multiline_end(current, quote) {
                examples.push(opening..start + close);
            }
            if delimiter.is_some() || table || mapping.is_some() || scalar.is_some() {
                spans.push(start..end);
            }
            public_string = None;
            delimiter = None;
            table = false;
            mapping = None;
            explicit = None;
            scalar = None;
            continue;
        }
        if let Some(quote) = delimiter {
            spans.push(start..end);
            if multiline_end(body, quote).is_some() {
                delimiter = None;
            }
            continue;
        }
        if body.is_empty() {
            continue;
        }
        let indent = Indent::of(&line[..line.len() - body.len()]);
        // Scalar content is literal even when it resembles a TOML assignment.
        if scalar.is_some_and(|parent| indent.deeper_than(parent)) {
            spans.push(start..end);
            continue;
        }
        scalar = None;
        if body.starts_with('#') {
            // A comment does not end the section or make its fields public.
            if table || mapping.is_some() {
                spans.push(start..end);
            }
            continue;
        }
        // A sequence may start at its parent's indentation. Its dash can
        // stand alone or precede another item, but "-name" is a key.
        let mut key = body;
        while let Some(rest) = key.strip_prefix('-')
            && (rest.is_empty() || rest.starts_with([' ', '\t']))
        {
            key = rest.trim_start();
        }
        let item = key.len() < body.len();
        mapping =
            mapping.filter(|&parent| indent.deeper_than(parent) || (indent == parent && item));
        // An explicit YAML key and its value indicator occupy separate
        // lines at the same depth. Only blank lines and comments can intervene.
        let pending = explicit.take();
        // A child can start a string whose continuation is no longer indented.
        if let Some(caps) = MULTILINE.captures(key) {
            let secret = mapping.is_some() || table || secret_path(&caps[1]);
            if secret {
                spans.push(start..end);
            }
            let quote = caps.get(2).unwrap();
            if multiline_end(&key[quote.end()..], quote.as_str()).is_none() {
                if secret {
                    delimiter = Some(quote.as_str());
                } else {
                    public_string.get_or_insert((quote.as_str(), start));
                }
            } else if !secret
                && public_string.is_none()
                && let Some((_, rest)) = current.split_once(quote.as_str())
                && let Some(close) = multiline_end(rest, quote.as_str())
            {
                examples.push(start..end - rest.len() + close);
            }
        } else if mapping.is_none()
            && let Some(caps) = TABLE.captures(body)
        {
            table = secret_path(&caps[1]);
        } else if table {
            spans.push(start..end);
        } else {
            if mapping.is_some() {
                spans.push(start..end);
            }
            let parent = Indent::of(&line[..line.len() - key.len()]);
            let declaration = match pending {
                Some(Awaiting::Name(depth)) if indent.deeper_than(depth) => Some((depth, key)),
                _ => key
                    .strip_prefix('?')
                    .map(|rest| (parent, rest.trim_start())),
            };
            if let Some((depth, name)) = declaration {
                if name.is_empty() || name.starts_with('#') {
                    explicit = Some(Awaiting::Name(depth));
                } else if let Some(caps) = EXPLICIT.captures(name)
                    && (mapping.is_some() || secret_key(&caps[1]))
                {
                    explicit = Some(Awaiting::Colon(depth));
                }
            } else if let Some(caps) = MAPPING.captures(key)
                && caps.get(1).map_or_else(
                    || matches!(pending, Some(Awaiting::Colon(depth)) if depth == indent),
                    |name| mapping.is_some() || secret_key(name.as_str()),
                )
            {
                if caps.get(2).is_some() {
                    scalar = Some(parent);
                } else {
                    mapping.get_or_insert(parent);
                }
            }
        }
    }
    let open = table
        || explicit.is_some()
        || mapping.is_some()
        || scalar.is_some()
        || delimiter.is_some()
        || public_string.is_some();
    (spans, open)
}

fn multiline_end(line: &str, quote: &str) -> Option<usize> {
    // TOML basic strings allow escaped quotes. Literal strings do not.
    static BASIC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\\.|"{3,5}"#).unwrap());
    static LITERAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"'{3,5}").unwrap());
    if quote == "'''" {
        LITERAL.find(line).map(|m| m.end())
    } else {
        BASIC
            .find_iter(line)
            .find(|m| m.as_str().starts_with(quote))
            .map(|m| m.end())
    }
}

const POSSESSIVE: &str = r"'[sS]\b";

// In the prose reading, the next quote may open a phrase containing
// the apparent closing bracket. In r's/' it just ends the string.
fn possible_possessive(text: &str) -> bool {
    static PLAIN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"\A{POSSESSIVE}[^',{{}}\[\]\r\n]*")).unwrap());
    let Some(prefix) = PLAIN.find(text) else {
        return false;
    };
    let rest = &text[prefix.end()..];
    if let Some(quoted) = rest.strip_prefix('\'') {
        // A comma can be part of the phrase. Do not pair the end of a
        // closed literal with the opening quote of the next field name.
        return quoted.split_once('\'').is_some_and(|(phrase, after)| {
            phrase.contains(['}', ']'])
                && !after
                    .split_once('\'')
                    .is_some_and(|(_, tail)| tail.trim_start().starts_with([':', '=']))
        });
    }
    !rest.starts_with(['{', '['])
}

// An operator or tagged template may lead the next line. A YAML item starts a sibling,
// even though its dash also looks like a subtraction operator.
static EXPRESSION_CONTINUATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"\A{}(?:[`?.!<>=+*/%&|^(\[-]|\\\r?\n|\b(?:if|else|or|and|is|not|in|instanceof)\b)",
        *JS_GAP
    ))
    .unwrap()
});

// A collection can be the condition or either branch of a larger value.
// Only an outer separator ends that value. A cut or mismatched collection
// has no reliable boundary, so keep protecting the rest.
fn expression_end(
    text: &str,
    start: usize,
    literal_quotes: bool,
    nested: &mut std::collections::HashSet<usize>,
) -> Option<usize> {
    #[derive(Clone, Copy, PartialEq)]
    enum Frame<'a> {
        Close(u8),
        JavaScript,
        Python(&'a [u8]),
        Replacement,
        Format,
    }
    // A slash inside a character class or following an escape is part of
    // the pattern. Do not count any brackets until the closing slash.
    static JS_REGEX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A/(?:\\[^\r\n]|\[(?:\\[^\r\n]|[^\]\\\r\n])*\]|[^/\\\[\r\n])+/").unwrap()
    });
    // A Python prefix belongs to the opening quote. Require a whole
    // token so an apostrophe in a word like "user's" stays ordinary text.
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\b(?:[rub]|rb|br|(r?[ft]|[ft]r))\z").unwrap());
    let mut stack = Vec::new();
    let mut python_strings = 0;
    let bytes = text.as_bytes();
    // A field name can start with an operator word (e.g. "is-enabled").
    // A complete sibling field also ends an unquoted path ending in '\'.
    static SIBLING: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"\A\s*(?:-[ \t]+[\[{{-]|(?:-[ \t]+)?{}[ \t]*(?::|=(?:[^=>]|$)))",
            yaml_key()
        ))
        .unwrap()
    });
    let mut previous = None;
    let mut questions = 0usize;
    let mut i = start;
    while let Some(&byte) = bytes.get(i) {
        // Interpolations return to expression syntax until their matching
        // brace. Nested templates use the same stack without recursion.
        if stack.last() == Some(&Frame::JavaScript) {
            match byte {
                b'\\' => i += 1,
                b'`' => {
                    stack.pop();
                    previous = Some(byte);
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    stack.push(Frame::Close(b'}'));
                    previous = Some(b'{');
                    i += 1;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        // Python allows the same quote inside a replacement field as in
        // the surrounding string. Only literal text can close that string.
        match stack.last().copied() {
            Some(Frame::Python(quote)) => {
                if bytes[i..].starts_with(quote) {
                    stack.pop();
                    python_strings -= 1;
                    previous = Some(byte);
                    i += quote.len();
                } else if matches!(byte, b'{' | b'}') && bytes.get(i + 1) == Some(&byte) {
                    i += 2;
                } else if byte == b'{' {
                    stack.push(Frame::Replacement);
                    i += 1;
                } else if byte == b'\\' && matches!(bytes.get(i + 1), Some(b'\\' | b'\'' | b'"')) {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            Some(Frame::Replacement) if byte == b':' => {
                *stack.last_mut().unwrap() = Frame::Format;
                i += 1;
                continue;
            }
            Some(Frame::Replacement | Frame::Format) if byte == b'}' => {
                stack.pop();
                i += 1;
                continue;
            }
            Some(Frame::Format) => {
                if byte == b'{' {
                    stack.push(Frame::Replacement);
                }
                i += 1;
                continue;
            }
            _ => {}
        }
        if stack.is_empty() {
            match byte {
                b',' | b';' | b')' | b'}' | b']' => return Some(i),
                b'?' if bytes.get(i + 1) == Some(&b'?') => i += 1,
                b'?' if bytes.get(i + 1) != Some(&b'.') => questions += 1,
                b':' => questions = questions.saturating_sub(1),
                b'\n' if questions == 0 => {
                    let unfinished = previous.is_some_and(|op| b"?:&|>!=<+*/%^.-\\".contains(&op));
                    if SIBLING.is_match(&text[i..])
                        || (!unfinished && !EXPRESSION_CONTINUATION.is_match(&text[i..]))
                    {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        if i != start && matches!(byte, b'{' | b'[' | b'(') {
            nested.insert(i);
        }
        if matches!(byte, b'\'' | b'"') && i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            let prefix = PREFIX.captures(&text[..i]);
            if byte == b'\''
                && (prefix.is_none() || (literal_quotes && possible_possessive(&text[i..])))
            {
                previous = Some(byte);
                i += 1;
                continue;
            }
            if prefix.is_some_and(|caps| caps.get(1).is_some()) {
                let width = if bytes[i..].starts_with(&[byte; 3]) {
                    3
                } else {
                    1
                };
                stack.push(Frame::Python(&bytes[i..i + width]));
                python_strings += 1;
                i += width;
                continue;
            }
        }
        match byte {
            b'`' => stack.push(Frame::JavaScript),
            b'{' => stack.push(Frame::Close(b'}')),
            b'[' => stack.push(Frame::Close(b']')),
            b'(' => stack.push(Frame::Close(b')')),
            b'}' | b']' | b')' => {
                if stack.pop() != Some(Frame::Close(byte)) {
                    return None;
                }
                if stack.is_empty()
                    && questions == 0
                    && !EXPRESSION_CONTINUATION.is_match(&text[i + 1..])
                {
                    return Some(i + 1);
                }
            }
            b'"' | b'\'' if bytes[i..].starts_with(&[byte; 3]) => {
                let quote = &text[i..i + 3];
                i += 3;
                i += multiline_end(&text[i..], quote)?;
                // A Python triple-quoted value can precede a conditional.
                // An isolated TOML scalar still ends at its delimiter.
                if stack.is_empty()
                    && text[i..]
                        .trim_start_matches([' ', '\t'])
                        .starts_with(['\r', '\n', '#'])
                {
                    return Some(i);
                }
                previous = Some(byte);
                continue;
            }
            b'"' | b'\'' => loop {
                i += 1;
                if bytes.get(i)? == &byte {
                    break;
                }
                if bytes[i] == b'\\' && !(literal_quotes && byte == b'\'') {
                    i += 1;
                }
            },
            // Both / and // are arithmetic inside Python expressions.
            b'/' if python_strings > 0 => {}
            b'/' if text[i..].starts_with("/*") => {
                i += 2;
                i += text[i..].find("*/")? + 2;
                continue;
            }
            b'#' | b'/' if byte == b'#' || text[i..].starts_with("//") => {
                i += text[i..].find('\n')?;
                continue;
            }
            // Numbers, quoted strings and index expressions end an operand.
            // A division operator in turn starts the next expression.
            b'/' => match previous {
                Some(b'0'..=b'9' | b'"' | b'\'' | b'`' | b']') => {}
                Some(b'.') if matches!(&text[start..i], "." | "..") => {}
                None
                | Some(
                    b':' | b',' | b'=' | b'(' | b'[' | b'?' | b'!' | b';' | b'/' | b'&' | b'|',
                ) => {
                    i += JS_REGEX.find(&text[i..])?.end();
                    previous = Some(b'"');
                    continue;
                }
                Some(b'a'..=b'z' | b'A'..=b'Z' | b'_' | b'$' | b')') if stack.is_empty() => {}
                // An ambiguous slash cannot establish a safe boundary.
                _ => return None,
            },
            _ => {}
        }
        if !byte.is_ascii_whitespace() {
            previous = Some(byte);
        }
        i += 1;
    }
    None
}

// A literal containing only an opener has no children. In a line comment
// keep the next line protected unless the enclosing collection covers it.
fn isolated_opener(text: &str, field: Match, enclosed: bool) -> bool {
    let before = text[..field.start()].trim_end_matches([' ', '\t']);
    let after = text[field.end()..].trim_start_matches([' ', '\t']);
    (before.ends_with("/*") && after.starts_with("*/"))
        || (enclosed && before.ends_with("//") && after.starts_with(['\r', '\n']))
        || ['"', '\'', '`'].into_iter().any(|quote| {
            before.ends_with(quote)
                && after.strip_prefix(quote).is_some_and(|tail| {
                    let tail = tail.trim_start_matches([' ', '\t']);
                    tail.is_empty() || tail.starts_with([',', ';', '}', ']', ')', '\r', '\n'])
                })
        })
}

const JS_COMMENT: &str = r"/\*(?:[^*]|\*+[^*/])*\*+/|//[^\r\n]*[\r\n]";
const JS_ESCAPE: &str = r"\\u(?:[[:xdigit:]]{4}|\{[[:xdigit:]]+\})";
static JS_IDENTIFIER: LazyLock<String> =
    LazyLock::new(|| format!(r"(?:[A-Za-z0-9_$]|{JS_ESCAPE})+"));
static JS_MEMBER: LazyLock<String> = LazyLock::new(|| {
    format!(
        r#""(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`(?:[^`\\]|\\.)*`|{}"#,
        *JS_IDENTIFIER
    )
});

// JS comments can separate a property, its brackets and its value.
static JS_GAP: LazyLock<String> = LazyLock::new(|| format!(r"\s*(?:(?:{JS_COMMENT})\s*)*"));
static JS_PATH: LazyLock<String> = LazyLock::new(|| {
    let gap = &*JS_GAP;
    let name = &*JS_IDENTIFIER;
    let index = format!(r"\[{gap}(?:{}){gap}\]", *JS_MEMBER);
    format!(r"(?:{name}|{index})(?:{gap}(?:\.{gap}{name}|{index}))*")
});

fn secret_js_path(path: &str) -> bool {
    static PARTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(&format!(r"{JS_COMMENT}|({})", *JS_MEMBER)).unwrap());
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(JS_ESCAPE).unwrap());
    // Decode only bare identifiers for classification. Keep the original
    // spelling and byte offsets for the enclosing expression and its fields.
    PARTS
        .captures_iter(path)
        .filter_map(|c| c.get(1))
        .any(|part| {
            let name = part.as_str();
            if !name.contains('\\') || name.starts_with(['"', '\'', '`']) {
                return secret_key(name);
            }
            let mut decoded = String::new();
            let mut end = 0;
            for escape in ESCAPE.find_iter(name) {
                let digits = escape.as_str()[2..].trim_matches(['{', '}']);
                let Some(ch) = u32::from_str_radix(digits, 16)
                    .ok()
                    .and_then(char::from_u32)
                else {
                    return true;
                };
                decoded.push_str(&name[end..escape.start()]);
                decoded.push(ch);
                end = escape.end();
            }
            decoded.push_str(&name[end..]);
            secret_key(&decoded)
        })
}

// Find enclosing secret fields before JSON decoding can discard duplicate keys.
fn secret_containers(
    text: &str,
    examples: &[std::ops::Range<usize>],
) -> Vec<std::ops::Range<usize>> {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| {
        let gap = &*JS_GAP;
        let yaml_comments = r"\s+#[^\n]*\n\s*(?:#[^\n]*\n\s*)*";
        let js_path = &*JS_PATH;
        // Match the owner only. The expression scanner reads its whole
        // value, including any condition before the first group.
        Regex::new(&format!(
            r"(?:(?P<key>{})(?:{gap}|{yaml_comments}):|(?P<path>{}){gap}=|(?P<js_path>{js_path}){gap}[:=]){gap}(?:{YAML_MARK}\s+){{0,2}}(?P<open>[\[{{(])?",
            container_key(),
            toml_path()
        ))
        .unwrap()
    });
    let mut spans: Vec<std::ops::Range<usize>> = Vec::new();
    let mut nested = std::collections::HashSet::new();
    for caps in OPEN.captures_iter(text) {
        let field = caps.get(0).unwrap();
        let opener = caps.name("open");
        let start = opener.map_or(field.end(), |m| m.start());
        // Only skip brackets actually visited as nested collections.
        // A match inside a quote or comment may have skipped a real opener.
        if nested.contains(&start) {
            continue;
        }
        let secret = if let Some(path) = caps.name("js_path") {
            secret_js_path(path.as_str())
        } else if let Some(path) = caps.name("path") {
            secret_path(path.as_str())
        } else {
            // A string in the true branch of a ternary is a value. Its
            // colon introduces the other branch, not a child property.
            let branch = caps["key"].starts_with(['\'', '"'])
                && text[..field.start()]
                    .trim_end()
                    .strip_suffix('?')
                    .is_some_and(|before| {
                        before.trim_end_matches([' ', '\t']).ends_with(|c: char| {
                            c.is_alphanumeric()
                                || matches!(c, '_' | '$' | ')' | ']' | '\'' | '"' | '`')
                        })
                    });
            !branch && secret_key(&caps["key"])
        };
        if !secret {
            continue;
        }
        let index = examples.partition_point(|span| span.end <= start);
        let limit = examples
            .get(index)
            .filter(|span| span.contains(&start))
            .map_or(text.len(), |span| span.end);
        let enclosed = spans.last().is_some_and(|span| span.contains(&start));
        if spans.last().is_some_and(|span| span.end >= limit)
            || (opener.is_some() && isolated_opener(text, field, enclosed))
        {
            continue;
        }
        let mut end = expression_end(&text[..limit], start, false, &mut nested).unwrap_or(limit);
        // YAML can contain a possessive like "R's" or a literal backslash
        // before a quote. Protect both the data and code interpretations.
        static AMBIGUOUS: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(&format!(r"\\'|{POSSESSIVE}")).unwrap());
        if end < limit && AMBIGUOUS.is_match(&text[start..end]) {
            end =
                end.max(expression_end(&text[..limit], start, true, &mut nested).unwrap_or(limit));
        }
        // The field's own scalar is not its child. Protect only the
        // groups in the expression, never a directly assigned version.
        let Some(offset) = text[start..end].find(['[', '{', '(']) else {
            continue;
        };
        let start = start + offset;
        if let Some(last) = spans.last_mut()
            && start < last.end
        {
            last.end = last.end.max(end);
        } else {
            spans.push(start..end);
        }
    }
    spans
}

fn quoted_package_version(
    text: &str,
    name: Match,
    value: Match,
    protected: &impl Fn(usize) -> bool,
) -> bool {
    // KOREAN_CODE can match just the last word of input-otp = "1.2.3".
    let key = text[..name.end()]
        .rsplit(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        .next()
        .unwrap();
    let before = &text[..name.end() - key.len()];
    // Check outside quotes for form separators and dotted key continuations.
    let prefix = before.strip_suffix(['"', '\'']).unwrap_or(before);
    if !key.contains('-')
        || prefix
            .trim_end_matches([' ', '\t'])
            .ends_with(['&', '?', ';', '.'])
        || text[value.end() + 1..]
            .trim_start_matches([' ', '\t'])
            .starts_with(['&', ';'])
    {
        return false;
    }
    // Inspect JSON escapes without rewriting the original spelling.
    let version = if before.ends_with('"')
        && text[name.end()..].starts_with('"')
        && value.as_str().contains('\\')
        && let Ok(decoded) = serde_json::from_str::<String>(&text[value.start() - 1..=value.end()])
    {
        package_version(key, &decoded)
    } else {
        package_version(key, value.as_str())
    };
    version && !protected(name.start())
}

// Only a complete string paired directly with a package-shaped key can
// disambiguate a label. Never apply this to cut text, forms or ancestors.
fn package_version(name: &str, value: &str) -> bool {
    static PACKAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[a-z][a-z0-9]*(?:-[a-z0-9]+)+\z").unwrap());
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        let number = r"(?:0|[1-9][0-9]{0,4})";
        Regex::new(&format!(
            r"\A(?:[~^v]|[<>]=?|=)?{number}\.{number}\.{number}(?:-(?:alpha|beta|rc)(?:\.{number})?)?\z"
        )).unwrap()
    });
    if !name.contains('-') || !VERSION.is_match(value) || !PACKAGE.is_match(name) {
        return false;
    }
    let words = name_words(name);
    let last = words.last().unwrap();
    match label(name, &words, false) {
        Some(Label::Code) => has_part(CODE_NAMES, last),
        Some(Label::Hint) => matches!(last.as_str(), "SECRET" | "AUTH"),
        Some(Label::Secret) => {
            last == "TOKEN"
                && !name.starts_with("x-")
                && !has_part("API ACCESS REFRESH ID", &words[words.len() - 2])
        }
        None => false,
    }
}

/// A field whose name marks its values as secrets.
#[derive(Clone, Copy)]
struct Field {
    label: Label,
    password: bool,
    /// A Korean label leaves Hangul text such as `"비밀번호": "필수"` readable.
    korean: bool,
}

/// The English name that means the same as a Korean one of a secret, so that one set of rules judges both. A hint of
/// [`KOREAN_LABEL`] is a hint here as well.
fn in_english(name: &str) -> Option<&'static str> {
    static KOREAN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(r"(?i)(?:(?P<password>{KOREAN_PASSWORD})|(?P<secret>{KOREAN_SECRET})|(?P<code>{KOREAN_CODE})|(?:{KOREAN_HINT}))\z")).unwrap()
    });
    if name.is_ascii() {
        return None;
    }
    let caps = KOREAN.captures(name)?;
    Some(match caps.name("secret").map(|name| name.as_str()) {
        Some("패스코드") => "PASSCODE",
        Some(name) if name.ends_with('키') => "API_KEY",
        Some(_) => "PIN",
        None if caps.name("password").is_some() => "PASSWORD",
        None if caps.name("code").is_some() => "OTP",
        None if name.trim_start_matches(|c: char| !c.is_alphanumeric()) == "키" => "KEY",
        None if name.ends_with("증명") => "CREDENTIALS",
        None => "SECRET",
    })
}

impl Field {
    fn of(name: &str) -> Option<Self> {
        let known = |name: &str, korean| {
            label(name, &name_words(name), false).map(|label| Self {
                label,
                password: named(name, PASSWORD_PARTS),
                korean,
            })
        };
        known(name, false).or_else(|| known(in_english(name)?, true))
    }

    fn hides(self, value: &str) -> bool {
        // Punctuation around an ASCII value does not make it Hangul text.
        let eligible = !self.korean
            || value.is_ascii()
            || (value.contains(|c: char| c.is_ascii_alphanumeric())
                && !value.contains(|c: char| !c.is_ascii() && c.is_alphanumeric()));
        eligible && masks(Some(self.label), value, self.password)
    }
}

/// Upper-case words of a field name, split at `_`, `-`, `.` and lower-to-upper case changes in the last one (`accessToken`).
fn name_words(name: &str) -> Vec<String> {
    let mut segments: Vec<&str> = name.split(['_', '-', '.']).collect();
    let tail = segments.pop().unwrap_or(name);
    let b = tail.as_bytes();
    let at = (1..b.len())
        .rfind(|&i| b[i].is_ascii_uppercase() && b[i - 1].is_ascii_lowercase())
        .unwrap_or(0);
    let mut words: Vec<String> = segments.iter().map(|s| s.to_ascii_uppercase()).collect();
    if at > 0 {
        words.push(tail[..at].to_ascii_uppercase());
    }
    words.push(tail[at..].to_ascii_uppercase());
    words
}

fn named(name: &str, parts: &str) -> bool {
    has_part(parts, name_words(name).last().unwrap())
}

fn clock(value: &str) -> bool {
    let mut parts = value.split(':');
    let (Some(h), Some(m)) = (parts.next(), parts.next()) else {
        return false;
    };
    let s = parts.next();
    let digits = |t: &str, len: usize| t.len() == len && t.bytes().all(|b| b.is_ascii_digit());
    parts.next().is_none()
        && matches!(h.len(), 1 | 2)
        && h.bytes().all(|b| b.is_ascii_digit())
        && digits(m, 2)
        && s.is_none_or(|t| digits(t, 2))
}

pub fn would_mask(text: &str) -> bool {
    file_content(text, true) != text
}

const SECRET_URL_PARAMS: &str = "access_token refresh_token id_token token api_key apikey \
    client_secret password bearer jwt pat secret signature x-amz-signature x-goog-signature sig";
/// Names that also carry plain values (`?key=apples`, `?code=KR`), so the value must look like a secret.
const HINT_URL_PARAMS: &str = "auth session key code";

static URL_PARAM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([?#&;])([A-Za-z0-9_.~+%\-]+)=([^#&;\s"'<>]*)"#).unwrap());
static URL_USERINFO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"//(?P<userinfo>[^/\s?#@]+)@").unwrap());

// Both the early long-username rule and the URL pass can encounter code.
// Check through the delimiter: the first @ may be inside a character class.
fn userinfo_example(rest: &str) -> bool {
    static EXAMPLE: LazyLock<Regex> = LazyLock::new(|| {
        let redacted = r"(?i-u:\[(?:redacted|masked)\])";
        // Bound the service name like a word in reads_as_name, and reject mixed case.
        let qualifier = r"(?i-u:your)[-_](?:(?:[a-z]{1,24}|[A-Z]{1,24})[-_])?";
        let label = r"(?i-u:token|password|username|key)";
        // The backslash in a whitespace escape may itself be JSON-escaped.
        let class = r"\[\^(?:\\+s|[/#?])*@(?:\\+s|[/#?])*\][+*]";
        Regex::new(&format!(
            r"\A(?:{redacted}|<(?:{qualifier})?{label}>|{class}|\({class}\))@"
        ))
        .unwrap()
    });
    EXAMPLE.is_match(rest)
}

struct PatternMask<'a> {
    text: &'a str,
    tier: Tier,
    mask: &'a str,
}

impl regex::Replacer for PatternMask<'_> {
    fn replace_append(&mut self, caps: &Captures<'_>, dst: &mut String) {
        if self.tier == Tier::Model
            && let Some(userinfo) = caps.name("userinfo")
            && userinfo_example(&self.text[userinfo.start()..])
        {
            dst.push_str(&caps[0]);
        } else {
            caps.expand(self.mask, dst);
        }
    }
}

/// Masks sensitive URL parameters as `***` and URL userinfo as `***:***@`.
pub fn url_credentials(text: &str) -> String {
    url_credentials_for(text, Tier::Conservative)
}

fn url_credentials_for(text: &str, tier: Tier) -> String {
    let text = URL_PARAM.replace_all(text, |caps: &Captures| {
        let (name, value) = (&caps[2], &caps[3]);
        if encoded_cursor_secret(name, value)
            || (!value.is_empty()
                && url_param_label(name).is_some_and(|label| convicts(label, &form_decoded(value))))
        {
            format!("{}{name}=***", &caps[1])
        } else {
            caps[0].to_owned()
        }
    });
    let replacement = PatternMask {
        text: &text,
        tier,
        mask: "//***:***@",
    };
    URL_USERINFO.replace_all(&text, replacement).into_owned()
}

/// Masks text before storing or sending to a model (shared by owner input and the memory spool).
/// Strips NUL bytes first because Postgres text columns reject them and a NUL must not split a secret.
pub fn stored(text: &str) -> String {
    let text = url_credentials(&unjoined(
        &mask_key_blocks(&text.replace('\0', ""), KeySource::Prose),
        true,
        Tier::Conservative,
    ));
    masked_last(inline_credentials(text, Tier::Conservative))
}

fn inline_credentials(text: String, tier: Tier) -> String {
    static INLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?i)(?:^|\s)(?P<name>password|passwd|pw|api[_-]?key|access[_-]?token|token|bearer|jwt|pat)=(?P<value>(?:\\.|[^\s,;&|"'\\])+)"#,
        )
        .unwrap()
    });
    // An explicit assignment in code supplies context for a hint such as
    // `key`. Leave comparisons alone and keep trailing base64 padding.
    static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r#"(?:^|[\s(,])(?P<name>{FIELD_NAME})\s*(?P<assign>=)\s*(?P<value>(?:\\.|[^\s,;&|"'\\=])(?:\\.|[^\s,;&|"'\\])*)"#
        )).unwrap()
    });
    let pattern = match tier {
        Tier::Conservative => &INLINE,
        Tier::Model => &ASSIGNED,
    };
    if text.contains('=')
        && let Cow::Owned(masked) = mask_fields(&text, pattern, tier)
    {
        return masked;
    }
    text
}

/// Masks what [`stored`] does and also card, bank account and national ID numbers, for text a device collected.
/// Names and phone numbers stay. Other callers keep [`stored`]: some refuse a text that it changes.
pub fn captured(text: &str) -> String {
    numbers::mask(&stored(text), Tier::Conservative)
}

/// [`stored`] for every string of a JSON value. A field's name also judges every text and number inside a list or an
/// object under it, by the same rules as a direct text.
pub fn stored_json(content: &Value) -> Value {
    json(content, stored, None)
}

/// [`captured`] for a JSON value, with the names of [`stored_json`]. A card, account or ID number written as a JSON
/// number is masked too, and the name of an array labels each number in it.
pub fn captured_json(content: &Value) -> Value {
    Tier::Conservative.json(content)
}

impl Tier {
    // A bare hint in prose needs more than one word followed by a count.
    // Keep mixed-case credentials and interleaved letters and digits.
    fn supports(self, label: Label, value: &str) -> bool {
        self == Self::Conservative
            || label != Label::Hint
            || case_flips(value) >= 2
            || value
                .as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_digit() && w[1].is_ascii_alphabetic())
    }

    fn decoded(self) -> fn(&str) -> String {
        match self {
            Self::Conservative => captured,
            Self::Model => model_content,
        }
    }

    fn json(self, content: &Value) -> Value {
        json(content, self.decoded(), Some(self))
    }
}

/// Names and texts are judged without NUL bytes, which `mask` removes:
/// they must not split a label or a secret.
fn json(content: &Value, mask: fn(&str) -> String, numbers: Option<Tier>) -> Value {
    // `above` holds the fields around `content` whose names can convict a value, so ordinary names cost nothing below.
    fn walk(
        content: &Value,
        field: &str,
        above: &mut Vec<Field>,
        mask: fn(&str) -> String,
        numbers: Option<Tier>,
    ) -> Value {
        let concealed = |text: &str| {
            above.iter().any(|above| above.hides(text))
                || encoded_cursor_secret(field, text)
                || numbers.is_some_and(|tier| {
                    numbers::named(field, text, tier) || (content.is_number() && mask(text) != text)
                })
        };
        match content {
            Value::String(text) if concealed(&text.replace('\0', "")) => {
                Value::String(SECRET.into())
            }
            Value::Number(n) if concealed(&n.to_string()) => Value::String(SECRET.into()),
            Value::String(text) => Value::String(mask(text)),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|item| walk(item, field, above, mask, numbers))
                    .collect(),
            ),
            Value::Object(map) => {
                let mut masked = serde_json::Map::new();
                for (name, value) in map {
                    let name = name.replace('\0', "");
                    let outer = above.len();
                    if !value.as_str().is_some_and(|s| package_version(&name, s)) {
                        // A secret ancestor keeps the usual token rules for the entire subtree.
                        let label = if outer > 0 && pagination_token(&name) {
                            "token"
                        } else {
                            &name
                        };
                        above.extend(Field::of(label));
                    }
                    let value = walk(value, &name, above, mask, numbers);
                    above.truncate(outer);
                    let mut name = mask(&name);
                    // Two names can mask to one text. Both values stay.
                    while masked.contains_key(&name) {
                        name = format!("{name} #{}", masked.len() + 1);
                    }
                    masked.insert(name, value);
                }
                Value::Object(masked)
            }
            other => other.clone(),
        }
    }
    walk(content, "", &mut Vec::new(), mask, numbers)
}

fn form_decoded(text: &str) -> String {
    // Escape decoded `&` and `=` so the form parser treats them as characters of the text.
    let escaped = text.replace('&', "%26").replace('=', "%3D");
    url::form_urlencoded::parse(escaped.as_bytes())
        .map(|(n, _)| n.into_owned())
        .collect()
}

// Check the decoded form value without changing the spelling of a safe cursor.
fn encoded_cursor_secret(name: &str, value: &str) -> bool {
    if !value.contains(['%', '+']) || !pagination_token(name) {
        return false;
    }
    // Bound the work as for URL parameter names. Check userinfo at each
    // layer before a literal plus in the password can turn into whitespace.
    let mut decoded = value.to_owned();
    for _ in 0..3 {
        let next = form_decoded(&decoded);
        if next == decoded {
            break;
        }
        if URL_USERINFO.is_match(&next) {
            return true;
        }
        decoded = next;
    }
    // Keep deeper encodings private rather than recursing into more layers.
    decoded != value && (form_decoded(&decoded) != decoded || stored(&decoded) != decoded)
}

fn url_param_label(name: &str) -> Option<Label> {
    let mut decoded = name.to_owned();
    for _ in 0..3 {
        let next = form_decoded(&decoded);
        if next == decoded {
            break;
        }
        decoded = next;
    }
    // Rust to_lowercase does not full-casefold ß/ſ.
    let folded = decoded.to_lowercase().replace('ß', "ss").replace('ſ', "s");
    let known = |n: &str| {
        if has_part(SECRET_URL_PARAMS, n) {
            Some(Label::Secret)
        } else if has_part(HINT_URL_PARAMS, n) {
            Some(Label::Hint)
        } else {
            None
        }
    };
    known(&folded).or_else(|| known(&folded.replace('-', "_")))
}

/// Masks the keys that begin with a known prefix: those that stand by themselves or, in the `late_pass`, those that a
/// hyphen joins to the word before them and those of [`LATE_PREFIX_GROUPS`].
/// An underscore joins no key: it holds the parts of one identifier together, and `sk_`, `am_` or `npm_` can be such a part.
fn prefixed(text: &str, late_pass: bool) -> Cow<'_, str> {
    let matcher = &*PREFIX;
    let bytes = text.as_bytes();
    let mut out: Option<String> = None;
    let (mut last, mut i) = (0, 0);
    let mut names = late_pass.then(|| vec![0; matcher.bodies.len()]);
    while i + 1 < bytes.len() {
        let (b0, b1) = (bytes[i] as usize, bytes[i + 1] as usize);
        if b0 < 128 && b1 < 128 {
            let slot = matcher.starts[b0][b1];
            if slot != 0 {
                let bucket = &matcher.buckets[usize::from(slot - 1)];
                if let Some(end) = match_prefix_at(matcher, text, i, bucket, names.as_deref_mut()) {
                    let buf = out.get_or_insert_with(|| String::with_capacity(text.len()));
                    buf.push_str(&text[last..i]);
                    let label = bucket
                        .iter()
                        .map(|&idx| matcher.rules[idx].prefix)
                        .find(|p| text[i..end].starts_with(p))
                        .unwrap_or("");
                    buf.push_str("«redacted:");
                    buf.push_str(label);
                    buf.push_str("…»");
                    last = end;
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    match out {
        None => Cow::Borrowed(text),
        Some(mut buf) => {
            buf.push_str(&text[last..]);
            Cow::Owned(buf)
        }
    }
}

/// The end of the key that begins at `i`. `names` is given in the late pass: for each kind of body, the end of the last one
/// that read as a name. A prefix whose text begins inside it is followed by a part of that name, so a long line is read only once.
fn match_prefix_at(
    matcher: &PrefixMatcher,
    text: &str,
    i: usize,
    bucket: &[usize],
    mut names: Option<&mut [usize]>,
) -> Option<usize> {
    let rest = &text.as_bytes()[i..];
    for &idx in bucket {
        let PrefixRule {
            prefix,
            body_idx,
            late,
            can_be_name,
        } = matcher.rules[idx];
        if !rest.starts_with(prefix.as_bytes()) {
            continue;
        }
        // Reject here so the caller advances one byte and a match inside a word (`task-a.sk-…`) cannot swallow a real key.
        let late_pass = names.is_some();
        let starts = match text[..i].chars().next_back() {
            Some('-') => late_pass,
            before => late_pass == late && !before.is_some_and(token_char),
        };
        if !starts {
            continue;
        }
        let name_end = names
            .as_deref_mut()
            .filter(|_| can_be_name)
            .map(|ends| &mut ends[body_idx]);
        if name_end
            .as_ref()
            .is_some_and(|end| i + prefix.len() < **end)
        {
            return None;
        }
        if let Some(found) = matcher.bodies[body_idx].find(&text[i + prefix.len()..]) {
            let end = i + prefix.len() + found.end();
            if let Some(name_end) = name_end
                && reads_as_name(found.as_str())
            {
                *name_end = end;
                return None;
            }
            return (!text[end..].chars().next().is_some_and(token_char)).then_some(end);
        }
    }
    None
}

/// Prefixes whose letters ordinary names hold too: a language (`messages-sk-translations`), a country
/// (`messages-en-SG.properties`), a CSS class, a tool or a product. No name has a part such as `glpat-` or `AKIA`.
const NAME_PREFIXES: &str =
    "sk- SG. pypi- fal_ pplx- fc- hf_ r8_ npm_ exa_ mem0_ sk_ am_ xai- fw- fw_";

/// Whether the text after one of [`NAME_PREFIXES`] goes on as a name: its parts are words, numbers and times, and one of
/// them can be the short hash of a built file. A key has a long part that mixes digits and cases.
fn reads_as_name(body: &str) -> bool {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:[A-Za-z]{0,24}\d{0,4}|\d{1,14}[A-Za-z]{0,2}|\d{8}T\d{4,6}Z?)\z").unwrap()
    });
    let plain = |part: &&str| {
        // Short ASCII words always match the first alternative and need no case check.
        if part.len() < 8 && part.as_bytes().iter().all(u8::is_ascii_alphabetic) {
            return true;
        }
        PART.is_match(part) && (part.len() < 8 || part.len() >= 4 * (case_flips(part) + 1))
    };
    let mut others = body
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !plain(part));
    others.next().is_none_or(|hash| hash.len() <= 8) && others.next().is_none()
}

fn assigned(name: &str, value: &str) -> String {
    if template(value) {
        return value.to_owned();
    }
    let parts: Vec<String> = name.split('_').map(str::to_ascii_uppercase).collect();
    let (quote, inner, rest) = match value
        .chars()
        .next()
        .filter(|&q| q == '"' || q == '\'')
        .and_then(|q| closing_quote(value, q))
    {
        Some(end) => (&value[..1], &value[1..end], &value[end..]),
        None => {
            let end = value.find(char::is_whitespace).unwrap_or(value.len());
            ("", &value[..end], &value[end..])
        }
    };
    let password = parts.iter().any(|p| has_part(PASSWORD_PARTS, p));
    // The words of a joined name (`refreshToken`) are read as in any other field.
    if !masks(label(name, &parts, true), inner, password) && !conceal(name, inner, false) {
        return value.to_owned();
    }
    format!("{quote}{SECRET}{rest}")
}

/// The lines of a file's private key blocks: a range between the markers, or a search that matches one
/// line of a block, is plain base64 to [`file_content`], so a result is masked by what the whole file it came from
/// holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    key_lines: Vec<String>,
}

impl Held {
    /// What `text`, a whole file, holds.
    pub fn of(text: &str) -> Self {
        let masked = key_blocks(text);
        let key_lines = text
            .split('\n')
            .zip(masked.split('\n'))
            .filter(|(line, mask)| *mask == KEY_MASK && *line != KEY_MASK)
            .map(|(line, _)| line.trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect();
        Self { key_lines }
    }

    pub fn join(&mut self, other: Self) {
        self.key_lines.extend(other.key_lines);
        // Longest first, so a line that ends another is not masked in its place.
        self.key_lines.sort_by_key(|v| Reverse(v.len()));
        self.key_lines.dedup();
    }

    /// `text`, shown from these files, with each line ending in a key block's line as [`KEY_MASK`] after its gutter
    /// (a line number, a file name).
    pub fn mask(&self, text: &str) -> String {
        text.split('\n')
            .map(|line| {
                let end = line.trim_end();
                match self.key_lines.iter().find(|k| end.ends_with(k.as_str())) {
                    Some(k) => format!(
                        "{}{KEY_MASK}{}",
                        &end[..end.len() - k.len()],
                        &line[end.len()..]
                    ),
                    None => line.to_owned(),
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn closing_quote(value: &str, quote: char) -> Option<usize> {
    let mut chars = value.char_indices().skip(1);
    while let Some((i, ch)) = chars.next() {
        if quote == '"' && ch == '\\' {
            chars.next();
        } else if ch == quote {
            return Some(i);
        }
    }
    None
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn memory_results_keep_fields_and_lines_after_a_header() {
        let result = serde_json::json!({"hits": [{"ref": "page:orchard", "text": "X-Api-Key: placeholder\nAmount=42000", "password": "sample"}], "next": 42});
        assert_eq!(stored_json(&result), serde_json::json!({"hits": [{"ref": "page:orchard", "text": format!("X-Api-Key: {SECRET}\nAmount=42000"), "password": SECRET}], "next": 42}));
    }

    #[test]
    fn a_secret_named_field_hides_lists_objects_and_numbers_under_it() {
        for (given, kept) in [
            (serde_json::json!({"password": ["orchard", ["harbor"]]}), serde_json::json!({"password": [SECRET, [SECRET]]})),
            (serde_json::json!({"password": {"value": "orchard", "set": true, "old": false, "hint": null}}), serde_json::json!({"password": {"value": SECRET, "set": true, "old": false, "hint": null}})),
            (serde_json::json!({"body": {"pin": 4821}}), serde_json::json!({"body": {"pin": SECRET}})),
            (serde_json::json!({"password": "orchard", "note": "harbor"}), serde_json::json!({"password": SECRET, "note": "harbor"})),
            (serde_json::json!({"key": ["simplicity", 12], "items": [{"quantity": 2}], "paid": true, "sent": false, "next": null}), serde_json::json!({"key": ["simplicity", 12], "items": [{"quantity": 2}], "paid": true, "sent": false, "next": null})),
        ] {
            assert_eq!(stored_json(&given), kept);
        }
    }

    #[test]
    fn two_names_that_mask_alike_keep_both_values() {
        let names = ["ghp_aaaaaaaaaa1", "ghp_aaaaaaaaaa2"];
        let masked = stored_json(&serde_json::json!({names[0]: "first", names[1]: "second"}));
        let values: Vec<_> = masked.as_object().unwrap().values().collect();
        assert_eq!(values, ["first", "second"], "{masked}");
        assert!(!masked.to_string().contains("ghp_aaaaaaaaaa"), "{masked}");
    }

    #[test]
    fn stored_leaves_text_without_a_secret_as_it_is() {
        for text in [
            "Plan the week, then book the dentist for Tuesday.",
            "한국어 문장도 그대로 남아야 합니다. 비밀번호를 바꾸는 방법을 알려 주세요.",
            "let x = 1;\nlet total = x + 2;\nPATH=/usr/bin\nHOME=/home/user\nexport EDITOR=vim",
            "See https://example.com/docs/page?lang=en#top for the details.",
            "The call is at 12:30, and the next one at 9:05:30.",
            "git clone https://github.com/example-org/app.git && cd app",
        ] {
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn a_key_of_the_cores_own_ids_stays_when_a_uuid_ends_in_digits() {
        const RUN: &str = "fea0fbb9-db1a-4234-8cba-2b7fb3c3e097";
        const CLAIM: &str = "87637934-10d1-4d01-8960-d0d881726107";
        const DIGEST: &str = "3f3d166b3507302c73e73bd519eb98cca0d940306e2f97040b466f2a13bd60af";
        for text in [
            format!("outward:{RUN}:{CLAIM}:{DIGEST}"),
            format!("outward:{CLAIM}:{RUN}:{DIGEST}"),
            format!("outward:{CLAIM}:{CLAIM}:{DIGEST}"),
        ] {
            assert_eq!(stored(&text), text);
        }
        // Assembled here so that no line of this file has the form of a token.
        let secret = ["AAHdqTcvCH1vGWJxfSeof", "SAs0K5PALDsaw"].concat();
        for (before, after) in [
            ("110201543", secret.as_str()),
            ("https://api.telegram.org/bot110201543", &secret),
            (CLAIM, &secret),
            ("110201543", DIGEST),
            ("x87637934-10d1-4d01-8960-d0d881726107", DIGEST),
            (CLAIM, &format!("{DIGEST}0")),
        ] {
            assert_eq!(
                stored(&format!("{before}:{after}")),
                format!("{before}:{SECRET}")
            );
        }
    }

    #[test]
    fn stored_masks_what_the_memory_spool_masks() {
        let key = format!("sk-{}", "a".repeat(30));
        let masked = stored(&format!("use {key} on https://user:pw@example.com/x?token={key}"));
        assert!(!masked.contains(&key) && !masked.contains("user:pw"), "{masked}");
    }

    #[test]
    fn stored_drops_a_nul_before_it_can_split_a_secret() {
        let (head, tail) = ("a".repeat(15), "a".repeat(15));
        let masked = stored(&format!("use sk-{head}\0{tail} now\0"));
        assert!(!masked.contains('\0') && !masked.contains(&head) && masked.starts_with("use ") && masked.ends_with(" now"), "{masked:?}");
        assert_eq!(stored("Plan\0 the week."), "Plan the week.");
    }

    #[test]
    fn a_part_of_a_file_is_masked_by_the_key_blocks_the_whole_file_holds() {
        let pem = ["-----BEGIN ", "PRIVATE KEY-----\nc3ludGhldGljIGJvZHkgb25l\nQUJD\n-----END ", "PRIVATE KEY-----\nplain\n"].concat();
        let mut held = Held::default();
        held.join(Held::of(&pem));
        assert_eq!(held.mask("3|c3ludGhldGljIGJvZHkgb25l\n4|QUJD\n5|plain"), format!("3|{KEY_MASK}\n4|{KEY_MASK}\n5|plain"));
        assert_eq!(held.mask("notes.txt:3:c3ludGhldGljIGJvZHkgb25l"), format!("notes.txt:3:{KEY_MASK}"));
        let open = ["-----BEGIN ", "PRIVATE KEY-----\nc3ludGhldGljIGJvZHkgb25l\n"].concat();
        assert_eq!(Held::of(&open), Held::default(), "an unclosed BEGIN is not a block");
    }

    #[test]
    fn exact_masks_every_occurrence_of_each_value() {
        let secrets = vec!["Bearer abc".to_owned(), "abc".to_owned()];
        assert_eq!(exact(&secrets, "sent Bearer abc and abc"), format!("sent {SECRET} and {SECRET}"));
        assert_eq!(exact(&[], "abc"), "abc");
        assert_eq!(exact(&[String::new()], "abc"), "abc");
    }

    #[test]
    fn exact_covers_the_longer_value_even_when_its_prefix_is_first() {
        assert_eq!(exact(&["abcd".into(), "abcdefghij".into()], "abcdefghij"), SECRET);
    }

    #[test]
    fn overlapping_exact_values_are_one_mask_at_every_split() {
        let values = ["abcdefghij","hijKLMNOP","Pπ日","日abc"];
        let input = "ok abcdefghijKLMNOPπ日abc end";
        let expected = format!("ok {SECRET} end");
        assert_eq!(exact(&values.map(String::from),input),expected);
        for split in 0..=input.len() {
            let mut stream = Exact::new(values);
            let (a,b) = input.as_bytes().split_at(split);
            assert_eq!([stream.push(a),stream.push(b),stream.end()].concat(),expected.as_bytes(), "split {split}");
        }
    }

    #[test]
    fn streaming_exact_masks_at_every_split() {
        let (out1, exp1) = ("id: pässwörd-7 ok".as_bytes(), format!("id: {SECRET} ok"));
        for split in 0..=out1.len() {
            let mut m = Exact::new(["pässwörd-7"]);
            assert_eq!([m.push(&out1[..split]), m.push(&out1[split..]), m.end()].concat(), exp1.as_bytes(), "split at {split}");
        }
        let out2 = b"a=mail-pass-7f3k b=mail-key-90xq";
        for split in 0..=out2.len() {
            let mut m = Exact::labelled([
                (b"mail-pass-7f3k".into(), b"[secret MAIL_PASSWORD]".into()),
                (b"mail-key-90xq".into(), b"[secret MAIL_KEY]".into()),
            ]);
            assert_eq!([m.push(&out2[..split]), m.push(&out2[split..]), m.end()].concat(), b"a=[secret MAIL_PASSWORD] b=[secret MAIL_KEY]", "split at {split}");
        }
    }

    #[test]
    fn a_value_that_holds_another_is_masked_whole() {
        let mut mask = Exact::new(["qjx", "token-qjx-long"]);
        assert_eq!(mask.push(b"id token-qjx"), b"id ");
        assert_eq!(mask.held(), b"token-qjx");
        assert_eq!(mask.end(), format!("token-{SECRET}").as_bytes());
        assert_eq!(mask.push(b"-long and qjx"), format!("{SECRET} and {SECRET}").as_bytes());
        assert_eq!(exact(&["token-qjx-long".into(), "qjx".into()], "id token-qjx-long and qjx"), format!("id {SECRET} and {SECRET}"));
    }

    #[test]
    fn a_value_cut_before_its_end_quote_does_not_open_the_next_line() {
        let cases = [
            // The first line lost its end, so the next quote begins a field and does not end the value.
            ("{\"note\":\"cut he\n{\"password\":\"hunter2\",\"n\":1}", "{\"note\":\"cut he\n{\"password\":\"{S}\",\"n\":1}"),
            ("{'note': 'cut he\n{'password': 'hunter2'}", "{'note': 'cut he\n{'password': '{S}'}"),
            ("NOTE=\"cut he\nlogin PASSWORD=\"hunter2\"\nend", "NOTE=\"cut he\nlogin PASSWORD=\"{S}\"\nend"),
            // A cut secret is masked, and so is the one on the next line. Its ordinary neighbour stays.
            ("{\"password\":\"hunt\n{\"password\":\"hunter2\"}", "{\"password\":\"{S}\n{\"password\":\"{S}\"}"),
            ("{\"password\":\"hunt\n{\"note\":\"stays\"}", "{\"password\":\"{S}\n{\"note\":\"stays\"}"),
            ("{\"api_key\":\"MIIB\nabcd\n{\"note\":\"stays\"}", "{\"api_key\":\"{S}\n{\"note\":\"stays\"}"),
            // A quote that can be either is read both ways, and what either finds is masked.
            ("1|{\"note\":\"cut\n2|\"password\":\"hunter2\"}", "1|{\"note\":\"cut\n2|\"password\":\"{S}\"}"),
            ("NOTE=\"cut\nPASSWORD=\")hunter2\"", "NOTE=\"cut\nPASSWORD=\"{S}\""),
            ("PASSWORD=\"hunt\nlogin PASSWORD=\"hunter2\"", "PASSWORD=\"{S}\"{S}\""),
            ("a.json:3:{\"api_key\":\"MIIB\n.env:1:PASSWORD=\"hunter2\"", "a.json:3:{\"api_key\":\"{S}\"{S}\""),
            ("{\"api_key\":\"MIIB\nexport DB_PASSWORD=\"hunter2\"", "{\"api_key\":\"{S}\"{S}\""),
            ("{\"a\":\"cut\n{\"note\":\"cut\n-\"password\":\"hunter2\"}", "{\"a\":\"cut\n{\"note\":\"cut\n-\"password\":\"{S}\"}"),
            // A masked value that ends like a name hides nothing after it.
            ("request body={\"token\":\"QUJDRUY=\"} password=\"hunter2\"", "request body={\"token\":\"{S}\"} password=\"{S}\""),
            ("{'token': 'QUJDRUY='} password='hunter2'", "{'token': '{S}'} password='{S}'"),
            ("PASSWORD=\"a token='b\" API_KEY='hunter2'", "PASSWORD=\"{S}\" API_KEY='{S}'"),
            ("{\"password\": \"TOKEN='\" + t + \"'\"}", "{\"password\": \"{S}\" + t + \"'\"}"),
            // A value that really holds line ends is masked to its own end quote.
            ("<server apiKey=\"MIIBaaaa\nbbbbTAIL=\"/>", "<server apiKey=\"{S}\"/>"),
            ("<server apiKey=\"MIIBaaaa\nbbbbTAIL=\"></server>", "<server apiKey=\"{S}\"></server>"),
            ("Use `API_KEY=\"MIIBaaaa\nbbbbTAIL=\"`.", "Use `API_KEY=\"{S}\"`."),
            ("echo API_KEY=\"MIIBaaaa\nbbbbTAIL=\">.env", "echo API_KEY=\"{S}\">.env"),
            ("password = \"one\ntwo: \"+suffix", "password = \"{S}\"+suffix"),
            ("API_KEY=\"\nTAIL=\"/>", "API_KEY=\"{S}\"/>"),
            ("<a note=\"x\ny=\"/><b password=\"hunter2\"/>", "<a note=\"x\ny=\"/><b password=\"{S}\"/>"),
            ("{\"password\":\"one\ntwo\nthree\",\"note\":\"stays\"}", "{\"password\":\"{S}\",\"note\":\"stays\"}"),
            ("API_KEY=\"MIIB\nabcd\nefgh=\"\nNOTE=\"stays\"", "API_KEY=\"{S}\"\nNOTE=\"stays\""),
            ("{\"api_key\": \"MIIB\nabcd\nefgh=\"}", "{\"api_key\": \"{S}\"}"),
            ("{\"note\":\"one\ntwo\",\"password\":\"hunter2\"}", "{\"note\":\"one\ntwo\",\"password\":\"{S}\"}"),
        ];
        for (text, masked) in cases {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
    }

    #[test]
    fn a_quoted_value_that_is_never_closed_is_masked_to_the_end() {
        let masked = [
            ("{\"user\":\"casey\",\"password\":\"hunt", "{\"user\":\"casey\",\"password\":\"{S}"),
            ("{'api_key': 'abc12", "{'api_key': '{S}"),
            ("login PASSWORD=\"hunt", "login PASSWORD=\"{S}"),
            ("set token='abc\nand the next line", "set token='{S}"),
            ("{\"api_key\":\"MIIB\nabcd\nefgh", "{\"api_key\":\"{S}"),
            ("{\"password\":\"hunt\\", "{\"password\":\"{S}"),
            ("NOTE=\"cut he PASSWORD=\"hunt", "NOTE=\"cut he PASSWORD=\"{S}"),
            ("it's login password='hunt", "it's login password='{S}"),
            ("a.json:3:{\"api_key\":\"MIIB\n.env:1:PASSWORD=\"hunt", "a.json:3:{\"api_key\":\"{S}\"{S}"),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        // The last quote of these closes a text, or its field has no secret name.
        let kept = [
            "grep \"TOKEN=\" .env and read what it prints",
            "Use `password=\"` here, then plain words",
            "{\"note\":\"it says PASSWORD=\"} then more text",
            "{\"note\":\"plain text that was cut",
            "NOTE=\"plain text\nthat was cut 12",
            "What does password=\" mean? Then summarise the report.",
            "if 'password=\"' in line:\n    count += 1\nreturn count",
            "curl \"https://x.test/\n?token=\" and rest",
            "{\"path\":\"C:\\\\\",\"note\":\"my token=\"} rest",
            "Run grep '\"password\":\"' app.log and tell me how many lines match.",
            "grep '\"token\": \"' app.log | wc -l\necho done",
            "if '\"api_key\":\"' in line:\n    count += 1\nreturn count",
            "line.includes('\"token\":\"')\nnext()",
            "Look for `\"password\": \"` in the file, then report.",
            "print(\"'token': '\")\nmore()",
            "They said \"wait here\nand left at 12:30",
            "{\"key\":\"apples and pears\nsold 12 today",
            "echo 'one\ntwo TOKEN=' and the rest stays",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_quoted_field_is_masked_whatever_value_stands_before_it() {
        let masked = [
            ("{\"user\":\"QUJDRUY=\"} password=\"hunter2\"", "{\"user\":\"QUJDRUY=\"} password=\"{S}\""),
            ("{'user': 'QUJDRUY='} password='hunter2'", "{'user': 'QUJDRUY='} password='{S}'"),
            ("[\"QUJDRUY=\"] DB_PASSWORD=\"hunter2\" and more", "[\"QUJDRUY=\"] DB_PASSWORD=\"{S}\" and more"),
            ("user: \"QUJDRUY=\", password = \"hunter2\"", "user: \"QUJDRUY=\", password = \"{S}\""),
            ("id=\"QUJDRUY=\" password=\"hunter2\"", "id=\"QUJDRUY=\" password=\"{S}\""),
            ("id='QUJDRUY=' password='hunter2'", "id='QUJDRUY=' password='{S}'"),
            ("{\"user\":\"QUJDRUY=\"} {\"password\":\"hunter2\"}", "{\"user\":\"QUJDRUY=\"} {\"password\":\"{S}\"}"),
            ("{'user':'QUJDRUY='} {'password':'hunter2'}", "{'user':'QUJDRUY='} {'password':'{S}'}"),
            ("{\"user\":\"QUJDRUY=\"} api_key=\"MIIB\nabcd\nefgh=\"", "{\"user\":\"QUJDRUY=\"} api_key=\"{S}\""),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "{\"user\":\"QUJDRUY=\"} note=\"plain words\"",
            "<a href=\"/l?page=2&token=\" class=\"big\" title=\"x\">text</a>",
            "url=\"https://x.test/?page=2&token=\"+tok+\"&page=\"+n+\".\"",
            "{\"q\":\"a=\"} b=\"c=\" d=\"e\"",
            "note=\"say password=\" and then name=\"casey\"",
            "url=\"https://x.test/?token=\"+token\nr=get(url, headers={\"a\":\"b\"})",
            "var u=\"/l?token=\"+t;f(\"a\");",
            "fetch(url=\"/x?token=\"+tok,\"GET\")",
            "$u=\"/x?token=\".$tok;\necho \"done\";",
            "He wrote 'a=' and then b='c'",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_plain_name_with_a_quoted_value_is_masked_and_ordinary_text_stays() {
        let masked = [
            ("password: \"hunter2\"", "password: \"{S}\""),
            ("db_password: 'hunter2'", "db_password: '{S}'"),
            ("api_key: \"abc123xyz\"  # note", "api_key: \"{S}\"  # note"),
            ("- token: \"abc123xyz\"", "- token: \"{S}\""),
            ("users:\n  - name: 'kim'\n    password: 'hunter2'\n    role: 'admin'", "users:\n  - name: 'kim'\n    password: '{S}'\n    role: 'admin'"),
            ("{ user: \"kim\", password: \"two words\" }", "{ user: \"kim\", password: \"{S}\" }"),
            ("12|  password: \"/hunt2\"", "12|  password: \"{S}\""),
            ("config.yml:12:password: \"hunter2\"", "config.yml:12:password: \"{S}\""),
            ("The password: \"hunter2\"", "The password: \"{S}\""),
            ("Here's the password: 'hunter2', keep it.", "Here's the password: '{S}', keep it."),
            ("Das neue password: \"abc123xyz\" gilt ab heute.", "Das neue password: \"{S}\" gilt ab heute."),
            ("새 password: \"hunter2\"", "새 password: \"{S}\""),
            ("p = input(\"Password: \")\npassword: \"hunter2\"", "p = input(\"Password: \")\npassword: \"{S}\""),
            ("password: \"hunter2", "password: \"{S}"),
            ("name: 'kim'\ntoken: 'abc123", "name: 'kim'\ntoken: '{S}"),
            ("password: \"hunt\nuser: \"bob\"", "password: \"{S}\nuser: \"bob\""),
            ("token: \"abc123\nuser: bob\nnote: \"x\"", "token: \"{S}\nnote: \"x\""),
            ("secret_key: \"correct-horse-12\"", "secret_key: \"{S}\""),
            ("key: \"aBcDeFgHiJkLmNoP\"", "key: \"{S}\""),
            ("key: \"abcd12-9f8e7d6c\"", "key: \"{S}\""),
            ("key: \"horsebattery12\"", "key: \"{S}\""),
            ("user: \"kim\" password: \"hunter2\" host: \"db\"", "user: \"kim\" password: \"{S}\" host: \"db\""),
            ("password: \"summer\" host=db", "password: \"{S}\" host=db"),
            ("The password: \"summer\".", "The password: \"{S}\"."),
            ("The password: \"hunter2\" works until Friday.", "The password: \"{S}\" works until Friday."),
            ("**password: \"summer\"**", "**password: \"{S}\"**"),
            ("<li>password: \"summer\"</li>", "<li>password: \"{S}\"</li>"),
            ("token: \"abc123\n비밀번호: \"hunter2\"", "token: \"{S}\n비밀번호: \"{S}\""),
            ("token: \"abc123\nverification code: \"482913\"", "token: \"{S}\nverification code: \"{S}\""),
            ("    12\tpassword: \"two words\"", "    12\tpassword: \"{S}\""),
            ("license_key: \"ABCDE-12345-FGHIJ-67890\"", "license_key: \"{S}\""),
            ("name: \"cut\npassword: \"hunter2\"", "name: \"cut\npassword: \"{S}\""),
            ("password: \"맑은 하늘 7\"", "password: \"{S}\""),
            ("secret: \"wJalrXUtnFEMI/K7MDENG\"", "secret: \"{S}\""),
            ("key: \"a8Fk29dLq0\"", "key: \"{S}\""),
            ("id: \"QUJDRUY=\" password: \"hunter2\"", "id: \"QUJDRUY=\" password: \"{S}\""),
            ("api_key: \"MIIB\n  abcd\n  efgh=\"", "api_key: \"{S}\""),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "name: \"casey\"",
            "title: \"Say hello\"",
            "description: 'What the agent does'",
            "appToken: \"App token\", typeToken: \"Enter an app token\",",
            "nodeToken: \"토큰\"",
            "token: '앱 토큰',",
            "request_key: \"digest-open-1\".into(),",
            "source_key: \"src:shared-01\",",
            "key: \"no_answer:q-2\"",
            "episode_key: \"msg:iso-a1\"",
            "key: \"lfm2.5-230m\"",
            "key: \"toolSchemasInContext\"",
            "The key: \"simplicity\"",
            "key: \"ArrowDown\"",
            "password: \"\"",
            "password: \"${DB_PASSWORD}\"",
            "token: '$TOKEN'",
            "token_file: \"/run/token\"",
            "type Token = { token: \"access\" | \"refresh\" };",
            "log(\"token: \" + token + \".\")",
            "console.log('password: ', pw, 'user: ', user)",
            "p = input(\"Password: \")\nq = input(\"Again: \")",
            "print(\"Token: \")\nprint(\"done\")",
            "let s = \"password: \"+pw+\"&\";",
            "grep 'password: ' app.log | grep 'user: '",
            "Look for `password: \"` in the file, then report.",
            "She asked for the password: \"what is it for?\" and left.",
            "He said the token: \"is it still valid today?\"",
            "Write the token: \"refresh\" or \"access\".",
            "Er fragte nach dem Token: \"Ist es noch gültig?\"",
            "Der Hinweis zum Passwort: \"Bitte ändern\"",
            "회의 메모: \"비밀번호 규칙을 정하자\"",
            "그가 말한 token: \"아직 쓸 수 있나요?\"",
            "오늘의 할 일: \"우유 사기\"",
            "Meeting pw: \"12:30\"",
            "It's the pass: 'mountain road'",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_yaml_value_on_the_next_line_or_behind_an_anchor_or_a_tag_is_masked() {
        let masked = [
            ("password:\n  \"hunter2\"", "password:\n  \"{S}\""),
            ("db:\n  password:\n    'hunter2'\n  user: 'kim'", "db:\n  password:\n    '{S}'\n  user: 'kim'"),
            ("- token:\r\n    \"abc123xyz\"\r\n", "- token:\r\n    \"{S}\"\r\n"),
            ("password: &pw \"hunter2\"", "password: &pw \"{S}\""),
            ("password: !!str 'two words'", "password: !!str '{S}'"),
            ("api_key: &k !vault \"abc123xyz\"  # note", "api_key: &k !vault \"{S}\"  # note"),
            ("password: !<tag:example.org:str> \"hunter2\"", "password: !<tag:example.org:str> \"{S}\""),
            ("password: &pw \"hunter2", "password: &pw \"{S}"),
            ("password:\n  hunter2", "password:\n  {S}"),
            ("note: !token: \"hunter2\"", "note: !token: \"{S}\""),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "password:\n  \"length\": 12",
            "token:\n  \"v1\": \"a\"\n  \"v2\": \"b\"",
            "token:\n  - \"first\"\n  - \"second\"",
            "token:\n\"next\"",
            "  password:\n  \"next\"",
            "He asked for the password:\n  \"What is it for?\"",
            "Type the token:\n  \"next\"",
            "if token:\n    \"none\"",
            "class Password:\n    'Holds a password.'",
            "title:\n  \"Release 12 notes\"",
            "name: &n \"casey\"",
            "label: !!str \"Kim 1234\"",
            "fn f(token: &mut String, key: &dyn Name) {}",
            "fn f(token: &str) -> &str {",
            "const PIN: &str = \"SELECT 1\";",
            "password: !secret mqtt_password",
            "MasterUserPassword: !Ref DbPassword",
            "Er fragte nach dem Token:\n  \"Ist es noch gültig?\"",
            "비밀번호 규칙:\n  \"여덟 글자\"",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_name_in_quotes_is_a_field_name() {
        let masked = [
            ("{\"비밀번호\": \"hunter2\"}", "{\"비밀번호\": \"{S}\"}"),
            ("{'새 비번': 'two words'}", "{'새 비번': '{S}'}"),
            ("{\"user\": \"kim\", \"암호\": \"/hunt2\", \"role\": \"admin\"}", "{\"user\": \"kim\", \"암호\": \"{S}\", \"role\": \"admin\"}"),
            ("\"패스워드\" : \"hunter2\"", "\"패스워드\" : \"{S}\""),
            ("{\"인증번호\": \"482913\"}", "{\"인증번호\": \"{S}\"}"),
            ("{\"토큰\": \"abc123xyz\"}", "{\"토큰\": \"{S}\"}"),
            ("{\"API 키\": \"abc123xyz\"}", "{\"API 키\": \"{S}\"}"),
            ("{\"비밀번호\": \"hunter2", "{\"비밀번호\": \"{S}"),
        ];
        for (text, masked) in masked {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        let kept = [
            "{\"이름\": \"김하나\", \"제목\": \"비밀번호 규칙\"}",
            "{\"비밀번호 규칙\": \"8 characters\"}",
            "{\"비밀번호 변경일\": \"2026-12-25\"}",
            "{\"비밀번호\": \"필수\"}",
            "{\"비번\": \"김하나\"}",
            "{\"토큰\": \"3000개\"}",
            "{\"스키\": \"resort2026\"}",
            "{\"키\": \"173cm\"}",
            "{\"인증번호\": \"없음\"}",
            "{\"확인번호\": \"482913\"}",
            "\"암호\"라는 말은 \"code\"와 다르다.",
            "그는 \"비밀번호\"를 \"잊었다\"고 말했다.",
        ];
        for text in kept {
            assert_eq!(file_content(text, false), text);
        }
        assert_eq!(
            stored_json(&serde_json::json!({"비밀번호": "hunter2", "회원_password": "가나", "계정": {"비번": ["abc", 1234, "필수"]}, "이름": "김하나", "토큰": "3000개"})),
            serde_json::json!({"비밀번호": SECRET, "회원_password": SECRET, "계정": {"비번": [SECRET, SECRET, "필수"]}, "이름": "김하나", "토큰": "3000개"})
        );
    }

    #[test]
    fn yaml_plain_scalars_keep_their_tag_and_anchor() {
        for (input, expected) in [
            ("password: !!str summer", "password: !!str {S}"),
            ("'password': !!str summer, user: kim", "'password': !!str {S}, user: kim"),
            ("  - token: &login abc123   \r\n", "  - token: &login {S}   \r\n"),
            ("\"password\": &pw summer", "\"password\": &pw {S}"),
            ("pin: !!int 4821", "pin: !!int {S}"),
            ("password: &pw !!str summer", "password: &pw !!str {S}"),
            ("password: !!str &pw summer", "password: !!str &pw {S}"),
            ("비밀번호: !!str summer", "비밀번호: !!str {S}"),
            ("비밀번호: !!str summer…", "비밀번호: !!str {S}"),
            ("비밀번호: &login summer…", "비밀번호: &login {S}"),
            ("- 개인 키: !!str summer", "- 개인 키: !!str {S}"),
            ("7|로그인 코드: !!int 483921", "7|로그인 코드: !!int {S}"),
            ("password: !Passw0rd & user: kim", "password: {S} & user: kim"),
        ] {
            assert_eq!(file_content(input, false), expected.replace("{S}", SECRET), "{input}");
        }
    }

    #[test]
    fn scalar_tags_keep_the_value_hidden_before_following_text() {
        for name in ["password", "비밀번호", "개인 키", "private_key"] {
            for rest in [" # comment", " in prose", "\t입니다", ". 다음 줄\r\n"] {
                let input = format!("{name}: !!str summer{rest}");
                assert_eq!(file_content(&input, false), format!("{name}: !!str {SECRET}{rest}"));
            }
        }
        assert_eq!(file_content("로그인 코드: !!int 483921입니다.", false), format!("로그인 코드: !!int {SECRET}입니다."));
        for input in [
            "비밀번호: !!str 필수 항목",
            "비밀번호: &login summer in prose",
            "password: !!str &login summer # comment",
            "password: &login !!str summer, id: 2",
            "password: !secret name # reference",
            "비밀번호: !secret name # reference",
        ] {
            assert_eq!(file_content(input, false), input, "{input}");
        }
    }

    #[test]
    fn a_tagged_word_can_also_introduce_another_secret() {
        for name in ["password", "비밀번호"] {
            for (value, expected) in [
                ("verification code is 000000!", "{S} code is {S}!"),
                ("Bearer a1B2c3D4e5F6g7H8i9J0", "{S} {S}"),
                ("password: summer", "{S} {S}"),
            ] {
                let input = format!("{name}: !!str {value}");
                let expected = format!("{name}: !!str {}", expected.replace("{S}", SECRET));
                assert_eq!(file_content(&input, false), expected, "{input}");
                assert_eq!(stored(&input), expected, "{input}");
            }
        }
    }

    #[test]
    fn yaml_scalars_hide_both_parts_of_a_key_pair() {
        for name in ["key", "키", "비밀번호"] {
            for mark in ["!!str", "&login", "!!str &login", "&login !!str"] {
                let lead = format!("{name}: {mark} ");
                for prefix in ["ASIA", "AKIA", "ghp_"] {
                    for body in ["A1".repeat(8), "A".repeat(16)] {
                        let input = format!("{lead}{prefix}{body}:test-tail");
                        assert_eq!(file_content(&input, false), format!("{lead}{SECRET}"));
                        assert_eq!(stored(&input), format!("{lead}{SECRET}"));
                    }
                }
            }
        }
    }

    #[test]
    fn yaml_references_and_code_are_not_plain_scalars() {
        for input in [
            "password: !secret name",
            "Password: !Ref Name",
            "password: !vault value",
            "password: !!custom value",
            "password: !!map value",
            "password: &pw !secret name",
            "password: !Ref &pw Name",
            "password: &pw value, user: kim",
            "password: &pw some prose here",
            "password: &pw",
            "password: !!str",
            "token: &str",
            "const SELECT_RUN_PIN: &str =",
            "fn use_it(token: &str) -> Result<()>",
            "fn use_it(token: &mut String, key: &dyn Name) {}",
            "fn use_it(\n    token: &mut String\n) {}",
            "const PIN: &str = \"SELECT 1\";",
            "title: !!str summer",
            "비밀번호: !secret name",
            "비밀번호: !!str 필수",
            "비밀번호: &login 여름",
        ] {
            assert_eq!(file_content(input, false), input, "{input}");
        }
    }

    #[test]
    fn an_anchor_or_a_tag_stands_after_a_quoted_name_too() {
        for (text, masked) in [
            ("\"password\": &pw \"hunter2\"", "\"password\": &pw \"{S}\""),
            ("'password': !!str 'two words'", "'password': !!str '{S}'"),
            ("{\"api_key\": !vault \"abc123xyz\", \"user\": \"kim\"}", "{\"api_key\": !vault \"{S}\", \"user\": \"kim\"}"),
            ("\"비밀번호\": &pw \"hunter2\"", "\"비밀번호\": &pw \"{S}\""),
            ("\"password\": !!str \"hunter2", "\"password\": !!str \"{S}"),
            ("\"password\": &pw\n  \"hunter2\"", "\"password\": &pw\n  \"{S}\""),
            ("password: &pw\n  \"hunter2\"", "password: &pw\n  \"{S}\""),
            ("- token: &t\r\n    'abc123xyz'", "- token: &t\r\n    '{S}'"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "\"title\": &t \"Release 12 notes\"",
            "\"password\": !secret mqtt_password",
            "'password': *pw",
            "\"label\": !!str \"Kim 1234\"",
            "title: &t\n  \"Release 12 notes\"",
            "if token: &x\n  \"none\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_field_after_a_cut_value_is_masked() {
        for (text, masked) in [
            ("{\"name\": \"cut\n12|\"비밀번호\":\"hunter2\"}", "{\"name\": \"cut\n12|\"비밀번호\":\"{S}\"}"),
            ("{'name': 'cut\n12|'새 비번': 'hunter2'}", "{'name': 'cut\n12|'새 비번': '{S}'}"),
            ("{\"name\": \"cut\n\"암호\":\"hunter2\"}", "{\"name\": \"cut\n\"암호\":\"{S}\"}"),
            ("notes.json-12-\"name\": \"cut\nnotes.json-13-\"비밀번호\":\"hunter2\"", "notes.json-12-\"name\": \"cut\nnotes.json-13-\"비밀번호\":\"{S}\""),
            ("{\"password\": \"abc\n12|\"비밀번호\":\"hunter2\"}", "{\"password\": \"{S}\n12|\"비밀번호\":\"{S}\"}"),
            ("{\"name\": \"cut\n12|\"비밀번호\":\"hunter2", "{\"name\": \"cut\n12|\"비밀번호\":\"{S}"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "{\"name\": \"cut\n12|\"제목\":\"규칙 12\"}",
            "{\"name\": \"cut\n12|\"비밀번호 규칙\":\"8 characters\"}",
            "{\"name\": \"one\ntwo\", \"제목\": \"비밀번호\"}",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_path_under_a_korean_key_or_code_name_stays() {
        for (text, masked) in [
            ("{\"비밀번호\": \"/hunt2\"}", "{\"비밀번호\": \"{S}\"}"),
            ("{\"패스워드\": \"~hunt2\"}", "{\"패스워드\": \"{S}\"}"),
            ("{\"API 키\": \"abc123xyz\"}", "{\"API 키\": \"{S}\"}"),
            ("{\"PIN 번호\": \"4829\"}", "{\"PIN 번호\": \"{S}\"}"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "{\"API 키\": \"/run/keys/api\"}",
            "{\"패스코드\": \"/etc/harbor/code\"}",
            "{\"PIN 번호\": \"~/pin\"}",
            "{'핀 코드': '/run/pin'}",
            "{\"api_key\": \"/run/keys/api\"}",
            "API 키: /run/keys/api",
        ] {
            assert_eq!(file_content(text, false), text);
        }
        let paths = serde_json::json!({"API 키": "/run/keys/api", "패스코드": ["~/code"], "password": "kim"});
        assert_eq!(stored_json(&paths), serde_json::json!({"API 키": "/run/keys/api", "패스코드": ["~/code"], "password": SECRET}));
    }

    #[test]
    fn names_in_numbered_lines_and_of_several_parts_are_read_alike() {
        for (text, masked) in [
            ("12|password:\n13|  \"hunter2\"", "12|password:\n13|  \"{S}\""),
            ("12|  - token:\n13|      'abc123xyz'", "12|  - token:\n13|      '{S}'"),
            ("12|\"password\":\n13|  \"hunter2\"", "12|\"password\":\n13|  \"{S}\""),
            ("12|\"비밀번호\":\n13|  \"hunter2\"", "12|\"비밀번호\":\n13|  \"{S}\""),
            ("{\"회원-비밀번호\": \"hunter2\"}", "{\"회원-비밀번호\": \"{S}\"}"),
            ("{'db.암호': 'hunter2'}", "{'db.암호': '{S}'}"),
            ("password: \"summer\" 사용자: \"kim\"", "password: \"{S}\" 사용자: \"kim\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "12|title:\n13|  \"Release 12 notes\"",
            "12|password:\n13|  \"length\": 12",
            "12|if token:\n13|    \"none\"",
            "12|  password:\n13|  \"next\"",
            "12|\"title\":\n13|  \"Release 12 notes\"",
            "{\"회원-이름\": \"kim 1234\"}",
            "token: \"refresh\" 로 바꾼 뒤 결과: 정상",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_field_on_the_line_below_a_quoted_name_is_no_value_of_it() {
        for (text, masked) in [
            ("\"database\": &db\n  \"password\": \"hunter2\"", "\"database\": &db\n  \"password\": \"{S}\""),
            ("\"db\": !!map\n  \"api_key\": \"abc123xyz\"", "\"db\": !!map\n  \"api_key\": \"{S}\""),
            ("\"database\":\n  \"password\": \"hunter2\"", "\"database\":\n  \"password\": \"{S}\""),
            ("12|\"database\":\n13|  \"비밀번호\": \"hunter2\"", "12|\"database\":\n13|  \"비밀번호\": \"{S}\""),
            ("'database':\n  'password' : 'hunter2'", "'database':\n  'password' : '{S}'"),
            ("\"tokens\":\n  \"user\": \"kim\"\n  \"token\": \"abc123xyz\"", "\"tokens\":\n  \"user\": \"kim\"\n  \"token\": \"{S}\""),
            ("12|\"password\": &a\n13|  \"hunter2\"", "12|\"password\": &a\n13|  \"{S}\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "\"database\": &db\n  \"name\": \"kim\"",
            "\"password\":\n  \"length\": \"12 or more\"",
            "\"token\":\n  \"kind\": \"access\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_name_and_its_value_can_stand_in_different_quotes() {
        for (text, masked) in [
            ("\"password\": 'hunter2'", "\"password\": '{S}'"),
            ("'비밀번호': \"two words\"", "'비밀번호': \"{S}\""),
            ("{'user': \"kim\", 'token': \"abc123xyz\"}", "{'user': \"kim\", 'token': \"{S}\"}"),
            ("\"password\": 'hunter2", "\"password\": '{S}"),
            ("{\"사용자_password\": \"hunter2\"}", "{\"사용자_password\": \"{S}\"}"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "\"title\": 'Release 12 notes'",
            "if '\"password\":' in line: print('found')",
            "body = '{\"token\":' + t + '}'",
            "grep '\"api_key\":' file | cut -d'\"' -f4",
            "'비밀번호': \"필수\"",
            "{'user': \"kim\", 'role': \"admin\"}",
            "\"token\": '' + token + ''",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_name_without_quotes_is_read_as_an_english_one() {
        for (text, masked) in [
            ("비밀번호: &a \"hunter2\"", "비밀번호: &a \"{S}\""),
            ("비밀번호: \"two words\"", "비밀번호: \"{S}\""),
            ("임시비밀번호: \"two words\"", "임시비밀번호: \"{S}\""),
            ("암호: \"/hunt2\"", "암호: \"{S}\""),
            ("비밀번호 = 'two words'", "비밀번호 = '{S}'"),
            ("- API 키: &a \"abc123xyz\"", "- API 키: &a \"{S}\""),
            ("비밀번호:\n  \"hunter2\"", "비밀번호:\n  \"{S}\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "비밀번호: \"여덟 글자\"",
            "비밀번호: &a \"여덟 글자\"",
            "제목: \"Release 12 notes\"",
            "토큰: \"3000개\"",
            "API 키: \"/run/keys/api\"",
            "비밀번호 규칙: \"two words\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn korean_labels_preserve_prose_and_mask_values_before_punctuation() {
        for value in ["summer…", "summer👍", "「summer」"] {
            assert_eq!(file_content(&format!("비밀번호: {value}"), false), format!("비밀번호: {SECRET}"));
        }
        assert_eq!(file_content("비밀번호: !hunter2 입니다", false), format!("비밀번호: {SECRET} 입니다"));
        for input in [
            "개인 키 (선택)", "액세스 키 (필수)", "인증 키 [옵션]",
            "액세스 키 ID를 입력하세요", "개인 키 PEM 파일을 저장하세요",
        ] {
            assert_eq!(file_content(input, false), input);
        }
    }

    #[test]
    fn korean_password_paths_need_an_assignment() {
        for name in ["password", "비밀번호", "비밀 번호", "비번", "암호", "패스워드"] {
            for separator in [": ", "="] {
                let field = format!("{name}{separator}");
                assert_eq!(stored(&format!("{field}/summer")), format!("{field}{SECRET}"));
            }
            let prose = format!("{name} /etc/example 경로를 확인하세요");
            assert_eq!(stored(&prose), prose);
        }
    }

    #[test]
    fn korean_sign_in_and_credential_names_match_english() {
        for (english, korean, value) in [
            ("login code", "로그인 코드", "483921"),
            ("login_code", "로그인코드", "483921"),
            ("credentials", "자격 증명", "a1BC23delta"),
            ("credentials", "자격증명", "a1BC23delta"),
        ] {
            for name in [english, korean] {
                assert_eq!(file_content(&format!("{name}: {value}"), false), format!("{name}: {SECRET}"));
                let ordinary = format!("{name}: enabled");
                assert_eq!(file_content(&ordinary, false), ordinary);
            }
        }
    }

    #[test]
    fn korean_owned_keys_match_english_with_or_without_a_space() {
        for (english, korean) in [
            ("private_key", "개인 키"),
            ("access_key", "액세스 키"),
            ("auth_key", "인증 키"),
        ] {
            for name in [english, korean, &korean.replace(' ', "")] {
                for val in ["summer", "\"summer\""] {
                    let input = format!("{name}: {val}");
                    assert_eq!(file_content(&input, false), input.replace("summer", SECRET), "{input}");
                }
                assert_eq!(stored_json(&serde_json::json!({name: "summer"})), serde_json::json!({name: SECRET}));
            }
        }
        for input in [
            "스키: abc123xyz", "쿠키: abc123xyz", "일개인키: summer", "개인 키워드: hello",
            "확인 코드: 483921", "확인번호: 483921", "토큰: 3000개", "개인 키: 필수",
        ] {
            assert_eq!(file_content(input, false), input);
        }
    }

    #[test]
    fn korean_plain_keys_keep_the_same_readable_identifiers_as_english() {
        for name in ["key", "키"] {
            let readable = format!("{name}: \"request-12\"");
            assert_eq!(file_content(&readable, false), readable);
            assert_eq!(file_content(&format!("({readable})"), false), format!("({readable})"));
            let random = format!("{name}: \"a1BC23delta\"");
            assert_eq!(file_content(&random, false), format!("{name}: \"{SECRET}\""));
        }
    }

    #[test]
    fn korean_and_english_two_word_fields_need_the_same_evidence() {
        for phrase in ["error code: 401", "오류 code: 401", "오류 코드: 401", "country code: KR", "국가 코드: KR"] {
            let text = format!("token: \"access\" {phrase}");
            assert_eq!(file_content(&text, false), text);
        }
        for field in ["회원 ID: \"kim\"", "member ID: \"kim\"", "회원 ID: kim", "member ID: kim"] {
            let text = format!("token: \"access\" {field}");
            assert_eq!(file_content(&text, false), text.replace("access", SECRET));
        }
        for name in ["로그인 코드", "login code"] {
            let text = format!("token: \"access\" {name}: 483921");
            assert_eq!(file_content(&text, false), format!("token: \"{SECRET}\" {name}: {SECRET}"));
        }
    }

    #[test]
    fn a_next_field_of_two_words_ends_a_value() {
        for (text, masked) in [
            ("password: \"summer\" API 키: \"abc123xyz\"", "password: \"{S}\" API 키: \"{S}\""),
            ("password: \"two words\" 새 비번: \"hunter2\"", "password: \"{S}\" 새 비번: \"{S}\""),
            ("password: \"summer\" 새 이름: \"kim\"", "password: \"{S}\" 새 이름: \"kim\""),
            ("password: \"summer\" 회원 ID: \"kim\"", "password: \"{S}\" 회원 ID: \"kim\""),
            ("password: \"summer\" verification code: \"482913\"", "password: \"{S}\" verification code: \"{S}\""),
            ("암호: &a 'two words' PIN 번호: '4829'", "암호: &a '{S}' PIN 번호: '{S}'"),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "token: \"refresh\" 로 바꾼 뒤 결과: 정상",
            "token: \"refresh\" and then: done",
            "token: \"expired\" the error code: 401",
            "password: \"string\" country code: KR",
            "제목: \"두 단어\" 새 이름: \"kim\"",
            "token: \"access\" 또는 \"refresh\" 가운데 하나",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_korean_passcode_or_pin_is_judged_as_an_english_one() {
        for (text, masked) in [
            ("패스코드: \"two words\"", "패스코드: \"{S}\""),
            ("passcode: \"two words\"", "passcode: \"{S}\""),
            ("PIN 번호: &a \"4829\" 오늘부터", "PIN 번호: &a \"{S}\" 오늘부터"),
            ("pin: &a \"4829\" from today", "pin: &a \"{S}\" from today"),
            ("패스코드: &a \"summer\".", "패스코드: &a \"{S}\"."),
            ("비밀 번호: \"two words\"", "비밀 번호: \"{S}\""),
            ("{\"비밀 번호\": \"hunter2\"}", "{\"비밀 번호\": \"{S}\"}"),
            ("비밀 번호는 hunter2", "비밀 번호는 {S}"),
            ("임시패스코드: \"two words\"", "임시패스코드: \"{S}\""),
            ("핀 코드:\n  \"4829\"", "핀 코드:\n  \"{S}\""),
        ] {
            assert_eq!(file_content(text, false), masked.replace("{S}", SECRET), "{text}");
        }
        for text in [
            "패스코드: \"네 자리 숫자\"",
            "PIN 번호: \"~/pin\"",
            "API 키: \"두 단어\"",
            "pin: \"two words\"",
            "패스코드: \"/etc/harbor/code\"",
        ] {
            assert_eq!(file_content(text, false), text);
        }
    }

    #[test]
    fn a_secret_named_field_is_masked_and_ordinary_text_stays() {
        let mask = |t: &str| t.replace("hunter2", SECRET).replace("abc123xyz", SECRET);
        let masked = [
            r#"{"user":"casey","password":"hunter2"}"#, r#"{"accessToken":"abc123xyz"}"#,
            "{'api_key': 'abc123xyz'}", r#"login password="hunter2" now"#, "set token='abc123xyz' please",
            "a=1&password=hunter2&b=2", "password=hunter2&a=1", "a=&password=hunter2",
            "password=hunter2&a=", "a=1&accessToken=abc123xyz", "1|password=hunter2&a=1",
            "note\npassword=hunter2&a=1", "user casey password: hunter2", "password: hunter2",
            "password: hunter2 ", "password: hunter2\r\n", "I set password=hunter2 in prose",
        ];
        let kept = [
            "I reset the password yesterday", "Remember the password: never write it down",
            r#""token_count": 12"#, "token_count: 12", "password_policy: strict",
            "The meeting is at: 09:15", "password: 09:15", "Call 415-555-0199 or +82 10 1234 5678 tomorrow",
            "a=1&phone=415-555-0199", "a=1&token_count=12", "a=1&password_policy=strict",
            "keyboard=clicky&a=1", "monkey=banana&a=1", "a|password=hunter2&b=1",
            "a=1&token=/usr/bin", "a=1&token=$HOME",
            "a=1&password=$HOME", "tokenizer: cl100k",
        ];
        for sf in [false, true] {
            for text in masked { assert_eq!(file_content(text, sf), mask(text), "sf={sf} {text}"); }
            for text in kept { assert_eq!(file_content(text, sf), text, "sf={sf} {text}"); }
        }
        let cases = [
            ("export API_KEY=abc123xyz\n", false, "export API_KEY={S}\n"),
            ("export API_KEY=abc123xyz\n", true, "export API_KEY={S}\n"),
            ("KEYBOARD=clicky\n", true, ""),
            ("SSH_AUTH_SOCK=/run/agent.sock\n", true, ""),
            ("a=1&password=/tmp/hunter2", false, "a=1&password={S}"),
            ("password: alpha.beta.gamma", false, "password: {S}"),
            (r#"{"password":"alpha\"beta"}"#, false, r#"{"password":"{S}"}"#),
            (r#"login password="alpha\"beta" now"#, false, r#"login password="{S}" now"#),
            (r"{'api_key': 'alpha\'beta'}", false, "{'api_key': '{S}'}"),
            ("PASSWORD=alpha\\&beta\n", true, "PASSWORD={S}\n"),
            ("PASSWORD=alpha\\&beta\n", false, "PASSWORD={S}\n"),
            ("PASSWORD=alpha\\\"beta\nX=1&Y=2\n", true, "PASSWORD={S}\nX=1&Y=2\n"),
            (r#"MY_PASSWORD_VALUE="a\"secret""#, true, r#"MY_PASSWORD_VALUE="{S}""#),
            (r#"MY_PASSWORD_VALUE="a\\" # keep"#, true, r#"MY_PASSWORD_VALUE="{S}" # keep"#),
        ];
        for (input, sf, exp) in cases {
            let expected = if exp.is_empty() { input.to_owned() } else { exp.replace("{S}", SECRET) };
            assert_eq!(file_content(input, sf), expected, "sf={sf} {input}");
        }
    }

    #[test]
    fn a_label_that_may_head_plain_text_masks_only_a_value_that_looks_like_a_secret() {
        let cases = [
            ("The key: simplicity.", "The key: simplicity."),
            ("The key: kJ8x2LpQ9zWm.", "The key: {S}."),
            (r#"const key = "theme";"#, r#"const key = "theme";"#),
            (r#"const key = "kJ8x2LpQ9zWm";"#, r#"const key = "{S}";"#),
            ("Pass: 12, Fail: 0", "Pass: 12, Fail: 0"),
            ("Pass: x7Kq92LmZp4, Fail: 0", "Pass: {S}, Fail: 0"),
            ("secret: be kind", "secret: be kind"),
            ("key: kQzXmPvLrTwNbYcHdGf", "key: {S}"),
            ("key: Simplicity", "key: Simplicity"),
            ("key: 2024-01-15", "key: 2024-01-15"),
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
        }
        let assignments = [
            ("KEY=theme\n", "KEY=theme\n"),
            ("KEY=kJ8x2LpQ9zWm\n", "KEY={S}\n"),
            ("PASS=12\n", "PASS=12\n"),
        ];
        for (input, exp) in assignments {
            assert_eq!(file_content(input, true), exp.replace("{S}", SECRET), "{input}");
        }
    }

    #[test]
    fn credential_aliases_only_apply_to_the_entire_name() {
        for name in ["Bearer", "JWT", "pAt"] {
            let text = format!("request {name}=orchard");
            assert_eq!(captured(&text), format!("request {name}={SECRET}"));
            let url = format!("https://example.org/?{name}=orchard");
            assert_eq!(model_content(&url), format!("https://example.org/?{name}=***"));
        }
        for name in ["flag_bearer", "decodeJwt", "test-pat", "JWT_ALGORITHM", "PAT_COUNT"] {
            let text = format!("{name}=orchard");
            assert_eq!(captured(&text), text);
            assert_eq!(model_content(&text), text);
        }
    }

    #[test]
    fn a_label_that_always_means_a_secret_masks_any_value() {
        let cases = [
            ("My password: hunter2", "My password: {S}"),
            ("pw: 0000", "pw: {S}"),
            ("My pin: 1234", "My pin: {S}"),
            ("token: letmein", "token: {S}"),
            ("api_key: letmein", "api_key: {S}"),
            ("client_secret: letmein", "client_secret: {S}"),
            ("db_pass: letmein", "db_pass: {S}"),
            ("sk-abcdefghij0123456789", "«redacted:sk-…»"),
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
        }
        assert_eq!(file_content("DB_PASS=letmein\n", true), format!("DB_PASS={SECRET}\n"));
    }

    #[test]
    fn a_korean_label_for_a_password_pin_or_key_masks_the_value_after_it() {
        let cases = [
            ("비밀번호: 1234", "비밀번호: {S}"),
            ("내 비밀번호는 hunter2야.", "내 비밀번호는 {S}야."),
            ("비번 0000", "비번 {S}"),
            ("임시비밀번호 = letmein", "임시비밀번호 = {S}"),
            ("암호: letmein", "암호: {S}"),
            ("핀 번호: 4821", "핀 번호: {S}"),
            ("PIN번호 4821", "PIN번호 {S}"),
            ("API 키: kJ8x2LpQ9zWm", "API 키: {S}"),
            ("키: kJ8x2LpQ9zWm", "키: {S}"),
            ("키: simplicity", "키: simplicity"),
            ("토큰: abc123xyz9", "토큰: {S}"),
            ("토큰 3000개 초과", "토큰 3000개 초과"),
            ("비밀번호 변경 방법", "비밀번호 변경 방법"),
            ("비밀번호를 입력하세요", "비밀번호를 입력하세요"),
            ("암호화: AES256", "암호화: AES256"),
            ("스키 2024", "스키 2024"),
            ("비밀번호: 09:15", "비밀번호: 09:15"),
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
        }
    }

    #[test]
    fn dependency_versions_keep_their_spelling_in_source_and_manifests() {
        for text in [
            "'input-otp': '^1.2.4'",
            r#""input-otp": "^1.2.4""#,
            r#""react-otp-input": "~3.1.0""#,
            r#""otp-auth": "~2.0.1""#,
            r#"{"next-auth":"5.0.0-beta.25","input-otp":"~3.1.x"}"#,
            r#"{"@scope/input-otp":"~1.2.4","auth-token":"~2.0.1 || ~3.0.0"}"#,
            r#""otp-lib": "1.2.4""#,
            r#""auth-token": ">=2.3.1-beta.1""#,
            r#""my-token-lib": ">=1.0.0""#,
            r#""widget-secret": "1.2.4-alpha.1""#,
            r#"{"input-otp":"\u005e1.2.4"}"#,
            "[dependencies]\ninput-otp = \"1.2.4\"\nwidget-token = \"^2.0.1\"\n",
            r#"{ "dependencies": { "input-otp": "^1.2.4", "auth-token": ">=2.3.1-beta.1" } }"#,
            r#"{"devDependencies":{"widget-otp":"v1.2.4","ui-token":"~2.0.1"}}"#,
        ] {
            assert_eq!(model_content(text), text);
            assert_eq!(file_content(text, false), text);
            assert_eq!(captured(text), text);
        }
    }

    #[test]
    fn dependency_names_do_not_exempt_codes_or_credentials() {
        for (text, expected) in [
            ("otp: 482910", "otp: {S}"),
            ("'otp': '482910'", "'otp': '{S}'"),
            (r#""otp": "123456""#, r#""otp": "{S}""#),
            (r#""input_otp": "482910""#, r#""input_otp": "{S}""#),
            ("otp=839201", "otp={S}"),
            ("otp=123456", "otp={S}"),
            (r#"otp: "839201""#, r#"otp: "{S}""#),
            ("totp: 192837", "totp: {S}"),
            ("one_time_code: 904-128", "one_time_code: {S}"),
            (r#"verification_code: "654321""#, r#"verification_code: "{S}""#),
            (r#""api_token": "real-secret-value-12345""#, r#""api_token": "{S}""#),
            (r#"{"input-otp":"482910","auth-token":"real-secret-value-12345"}"#,
             r#"{"input-otp":"{S}","auth-token":"{S}"}"#),
            (r#"{"otp":"1.2.4","api_token":"^1.2.4","password":"1.2.4"}"#,
             r#"{"otp":"{S}","api_token":"{S}","password":"{S}"}"#),
            (r#""input-otp": "^1.2.4 extra""#, r#""input-otp": "{S}""#),
            (r#""input-otp": "^1.2.4"#, r#""input-otp": "{S}"#),
            (r#""auth-token": "1.2.4-private-value-12345""#, r#""auth-token": "{S}""#),
            (r#"{"api-token":"1.2.4","access-token":"v1.2.4","client-secret":"1.2.4-alpha.1"}"#,
             r#"{"api-token":"{S}","access-token":"{S}","client-secret":"{S}"}"#),
            (r#""widget-key": "1.2.4-alpha.1""#, r#""widget-key": "{S}""#),
            (r#"{"password":{"input-otp":"^1.2.4"}}"#, r#"{"password":{"input-otp":"{S}"}}"#),
            ("input-otp=1.2.4&mode=login", "input-otp={S}&mode=login"),
            (r#"{"pin":"4829","passcode":"987654","client_secret":"private-value-12345"}"#,
             r#"{"pin":"{S}","passcode":"{S}","client_secret":"{S}"}"#),
        ] {
            let expected = expected.replace("{S}", SECRET);
            assert_eq!(model_content(text), expected, "{text}");
            assert_eq!(file_content(text, false), expected, "{text}");
            assert_eq!(captured(text), expected, "{text}");
        }
    }

    #[test]
    fn regex_and_division_keep_secret_object_boundaries() {
        for pattern in [
            r"/}/", r"/\//", r"/\/}/g", r"/[/}]/", r"/[}\](']/u", r"/a{1,3}/i",
            "12 / 3", "'12' / 2", r#""24"/3"#, "arr[0] / 2", "12 / 3 / 2",
            "12 / /}/.test(value)", "12 /* count */ / 2", "/* comment */ /}/",
        ] {
            let text = format!(
                "const config = {{password: {{pattern: {pattern}, 'input-otp': '^1.2.4'}}, dependencies: {{'input-otp': '^2.3.4'}}}};"
            );
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(stored(&text), expected);
            assert_eq!(captured(&text), expected);
            assert_eq!(file_content(&text, false), expected);
            assert_eq!(model_content(&text), expected);
        }
        for text in [
            "password: {pattern: /}, 'input-otp': '^1.2.4'",
            "password: {pattern: condition && /}/, 'input-otp': '^1.2.4'}",
        ] {
            assert_eq!(model_content(text), text.replace("^1.2.4", SECRET));
        }
    }

    #[test]
    fn computed_secret_properties_protect_only_their_own_values() {
        for owner in [
            r#"const config = {['password']:"#,
            r#"const config = {[ /* owner */ "pass\u0077ord" ] /* value */ :"#,
            r#"const config = {[`password`]:"#,
            r#"config['password'] ="#,
            r#"config[ "api_token" ] = "#,
            r#"config['password'].note ="#,
            r#"config.password['note'] ="#,
            r#"config['password'][0]['note'] ="#,
            r#"config['pass\u0077ord'] ="#,
        ] {
            let close = if owner.starts_with("const") { "}" } else { "" };
            let text = format!(
                "{owner} {{'input-otp': '^1.2.4'}}{close}; config['dependencies'] = {{'input-otp': '^2.3.4'}};"
            );
            let expected = text.replace("^1.2.4", SECRET);
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert_eq!(masked, expected, "{text}");
            }
        }
        let public = "const config = {['dependencies']: {'input-otp': '^1.2.4', 'otp': '482910'}};";
        assert_eq!(model_content(public), public.replace("482910", SECRET));
    }

    #[test]
    fn escaped_javascript_identifiers_keep_their_ownership() {
        for owner in [
            r"const config = {pass\u0077ord:",
            r"const config = {\u0070ass\u{77}ord:",
            r"const config = {api\u005ftoken:",
            r"const pass\u{0000077}ord =",
            r"config.pass\u0077ord.note =",
            r"config[pass\u0077ord] =",
            r"config.pass\u{77}ord['note'] =",
            r"config['account'].pass\u0077ord =",
        ] {
            let close = if owner.ends_with(':') { "}" } else { "" };
            let text = format!(
                "{owner} {{'input-otp': '^1.2.4'}}{close}; const d\\u0065pendencies = {{'input-otp': '^2.3.4', otp: '482910'}};"
            );
            let expected = text.replace("^1.2.4", SECRET).replace("482910", SECRET);
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert_eq!(masked, expected, "{text}");
            }
        }
    }

    #[test]
    fn escaped_single_quoted_owners_keep_their_children_private() {
        for owner in [r"'pass\x77ord'", r"'pass\u0077ord'", r"'api\x5ftoken'", r"'pass\u{77}ord'"] {
            let text = format!(
                "const config = {{{owner}: {{'input-otp': '^1.2.4'}}, 'dependencies': {{'input-otp': '^2.3.4'}}}};"
            );
            let expected = text.replace("^1.2.4", SECRET);
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert_eq!(masked, expected, "{text}");
            }
        }
    }

    #[test]
    fn public_choices_do_not_turn_strings_into_secret_keys() {
        for branch in [r"'it\'s ready'", r"'a\nb'", r"'c:\temp'", r"'pass\x77ord'"] {
            let text = format!("const config = enabled ? {branch} : {{'input-otp': '^2.3.4', 'otp': '482910'}};");
            let expected = text.replace("482910", SECRET);
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert_eq!(masked, expected, "{text}");
            }
            check_secret_then_dependency(&format!("const password = enabled ? {branch} : {{'input-otp': '^1.2.4'}};"));
        }
    }

    #[test]
    fn public_fields_end_secret_expressions() {
        for secret in ["password: {}", "password: C:\\private\\", "password: ./private/"] {
            for field in ["is-enabled", "not-found", "if-match", "else-if", "dependencies", "!!str dependencies", "&name dependencies"] {
                let text = format!("{secret}\n{field}: {{input-otp: '^2.3.4', otp: '482910'}}");
                for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                    assert!(masked.contains("^2.3.4"), "{text} -> {masked}");
                    assert!(!masked.contains("482910"), "{masked}");
                }
            }
        }
    }

    #[test]
    fn mixed_text_and_short_possessives_keep_their_secret_context() {
        for note in ["\u{00e9}r's", "\u{d55c}t's", "\u{1f600}x's", "t's", "R's", "rb's"] {
            check_secret_then_dependency(&format!(
                "password: {{note: {note} choice, mark: '}}', 'input-otp': '^1.2.4'}}"
            ));
        }
    }

    #[test]
    fn a_quote_after_a_possessive_can_open_a_phrase_containing_braces() {
        for note in [
            "R's '}'", "t's note '} text'", "rb's 'text }'", "f's 'a } b'",
            "R's '}', mark: 'ok'", "b's 'one, } two'", "R's '}, more'", "R's '}'s tail",
        ] {
            check_secret_then_dependency(&format!(
                "password: {{note: {note}, 'input-otp': '^1.2.4'}}"
            ));
        }
    }

    #[test]
    fn closed_python_strings_starting_with_s_release_public_versions() {
        for note in ["r's'", "r'S'", "r's/'", "r's folder/path/'", "r's ['", "r's {data}'", "f's!'"] {
            let text = format!(
                "password = {{'note': {note}}}\ndependencies = {{'_flag': True, 'input-otp': '^2.3.4', 'otp': '482910'}}"
            );
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(masked.contains("^2.3.4"), "{masked}");
                assert!(!masked.contains("482910"), "{masked}");
            }
        }
    }

    #[test]
    fn python_interpolations_keep_braces_inside_their_strings() {
        for note in [
            r#"f"{lookup["}"]}""#,
            r"f'{lookup['}']}'",
            r#"Rf"{{prefix}} {lookup["}"]}""#,
            r#"f"{f"{lookup["}"]}"}""#,
            r#"f"{data.get("}", {"}": 1})}""#,
            r#"f"{value:{width["}"]}.2f}""#,
            r#"f"{a // b} {lookup["}"]}""#,
            r#"f"""{lookup["""}"""]}""""#,
            r#"t"{lookup["}"]}""#,
            "f\"{lookup[  # }\n  \"}\"]}\"",
        ] {
            check_secret_then_dependency(&format!(
                "password = {{'note': {note}, 'input-otp': '^1.2.4'}}"
            ));
        }
    }

    #[test]
    fn python_string_prefixes_do_not_turn_opening_quotes_into_apostrophes() {
        for note in [
            "r'}'", "R'text }'", "b'}'", "u'}'", "Br'}'", "rB'}'",
            "f'}}'", "Fr'}}'", "rf'}}'", "t'}}'", "Tr'}}'", "rt'}}'",
            "r'''line\n}'''", "r\"}\"", "r'folder/path/'",
        ] {
            check_secret_then_dependency(&format!(
                "password = {{'note': {note}, 'input-otp': '^1.2.4'}}"
            ));
        }
    }

    #[test]
    fn python_secret_choices_cover_every_branch() {
        for expression in [
            "{} if enabled else @",
            "@ if enabled else {}",
            "get_config() if flags[0] else @",
            "{} if first else {} if second else @",
            "{} or @",
            "flags[0] and @",
            "{} \\\n if enabled \\\n else @",
            "'''fallback''' if enabled else @",
            "{} if '''condition''' else @",
        ] {
            let value = expression.replace('@', "{'input-otp': '^1.2.4'}");
            check_secret_then_dependency(&format!("password = {value}"));
        }
    }

    #[test]
    fn chained_indexes_keep_secret_conditions() {
        for condition in ["grid[0][1]", "read()[index]", "flags[0] /* index */ [1]", "find()\n[0]"] {
            check_condition(condition);
        }
    }

    #[test]
    fn arithmetic_and_regex_conditions_keep_secret_branches() {
        for condition in [
            "a * b", "a / b", "a % b", "a & b", "a | b", "a ^ b", "a ** b",
            r"/[},?]/.test(name)", r"/a\/b/.test(path)", "check() / 2",
        ] {
            check_condition(condition);
        }
    }

    #[test]
    fn condition_operators_can_cross_line_breaks() {
        for condition in [
            "mode\n === 'login'", "mode ===\n 'login'", "a\n * b", "a +\n b", "a\n / b",
            "left /* test */\n !== right", "flags\n .enabled", "a\n &&\n b",
        ] {
            check_condition(condition);
        }
    }

    fn check_condition(condition: &str) {
        let text = format!(
            "const config = {{password: {condition} ? {{'input-otp': '^1.2.4'}} : {{'auth-token': '1.2.3'}}, dependencies: {{'input-otp': '^2.3.4'}}}};"
        );
        for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
            assert!(!masked.contains("^1.2.4"), "{masked}");
            assert!(!masked.contains("1.2.3"), "{masked}");
            assert!(masked.contains("^2.3.4"), "{masked}");
        }
    }

    #[test]
    fn public_yaml_items_follow_closed_secret_values() {
        for secret in ["{input-otp: '^1.2.4'}", "[{input-otp: '^1.2.4'}]"] {
            let text = format!("- password: {secret}\n- input-otp: '^2.3.4'\n");
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("^1.2.4"), "{masked}");
                assert!(masked.contains("^2.3.4"), "{masked}");
            }
        }
    }

    #[test]
    fn secret_expressions_protect_both_branches_but_not_the_next_property() {
        for expression in [
            "enabled ? @ : {}",
            "enabled ? {} : @",
            "flags.enabled ? @ : @",
            "ready(a, b) ? @ : {}",
            "(a && b) ? {} : @",
            "flags[0] ? @ : {}",
            "flags[0] === true ? @ : {}",
            "check() !== 'off' ? {} : @",
            "enabled\n ? @\n : {}",
            "enabled && check() ? {} : @",
            "flags[0].ready && @",
            "enabled && @",
            "fallback ?? @",
            "enabled /* , */ ? @ : null",
            "enabled ? (ready ? @ : {}) : @",
            "mode === 'login' ? @ : {}",
            "enabled ?\n @\n :\n @",
            "enabled ? 'a,b' : @",
        ] {
            let value = expression.replace('@', "{'input-otp': '^1.2.4'}");
            let text = format!(
                "const config = {{password: {value}, dependencies: {{'input-otp': '^2.3.4'}}}};"
            );
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("^1.2.4"), "{masked}");
                assert!(masked.contains("^2.3.4"), "{masked}");
            }
        }
    }

    #[test]
    fn secret_expressions_protect_parenthesized_packages_only_inside_their_value() {
        for private in [
            r#"password: ({'input-otp': '^1.2.4'})"#,
            r#""password": ( ( [ { "input-otp": "^1.2.4" } ] ) )"#,
            r#"password: /* private */ ({ note: ")", 'auth-token': '^1.2.4' })"#,
            "password: // private\n  ({'input-otp': '^1.2.4'})",
            r#"password: (ok ? {'input-otp': '^1.2.4'} : {'auth-token': '^1.2.4'})"#,
            r#"password /* private */ : Object.freeze({'input-otp': '^1.2.4'})"#,
        ] {
            let text = format!("const config = {{{private}, dependencies: ({{'input-otp': '^2.3.4'}})}};");
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(stored(&text), expected);
            assert_eq!(captured(&text), expected);
            assert_eq!(file_content(&text, false), expected);
            assert_eq!(model_content(&text), expected);
        }
    }

    fn check_secret_then_dependency(secret: &str) {
        let text = format!("{secret}\n[dependencies]\ninput-otp = '^2.3.4'");
        for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
            assert!(!masked.contains("^1.2.4"), "{masked}");
            assert!(masked.ends_with("input-otp = '^2.3.4'"), "{masked}");
        }
    }

    #[test]
    fn a_secret_opener_in_text_cannot_hide_another_secret() {
        for example in [r#"const help = "password: {";"#, "/* password: { */"] {
            let text = format!("{example}\n[dependencies]\ninput-otp = '^2.3.4'");
            assert_eq!(model_content(&text), text);
        }
        for secret in [
            r#"const s = "password: {"; const password = {note: "}", 'input-otp': '^1.2.4'};"#,
            "// password: { \"\nconst password = {note: \"}\", 'input-otp': '^1.2.4'};",
            r#"const password = {note: "password: {", 'input-otp': '^1.2.4'};"#,
            r#"const password = { /* password: { */ 'input-otp': '^1.2.4'};"#,
            "const password = { // password: {\n 'input-otp': '^1.2.4'};",
        ] {
            check_secret_then_dependency(secret);
        }
    }

    #[test]
    fn secret_sections_include_commented_fields() {
        for secret in [
            "[password]\n# input-otp = '^1.2.4'",
            "password:\n  # 'input-otp': '^1.2.4'",
        ] {
            check_secret_then_dependency(secret);
        }
    }

    #[test]
    fn a_collection_after_a_multiline_example_has_its_own_boundary() {
        for description in ["description = '''\nnotes\n'''", "description = '''notes'''"] {
            check_secret_then_dependency(&format!(
                "{description}, password = [\n  {{ input-otp = '^1.2.4' }}\n]"
            ));
        }
    }

    #[test]
    fn nested_templates_do_not_close_secret_collections() {
        for template in [r"`outer ${`}`}`", r"`${`${`}`}`}`", r"`${{key: `}`}.key}`"] {
            check_secret_then_dependency(&format!(
                "const password = {{note: {template}, 'input-otp': '^1.2.4'}};"
            ));
        }
    }

    #[test]
    fn closed_flow_collections_release_later_dependencies() {
        for secret in [
            r#"password: {input-otp: "^1.2.4"}"#,
            r#"token = { input-otp = "^1.2.4" }"#,
            r#"password: [{note: "}", input-otp: "^1.2.4"}]"#,
            r#"password = { note = '}', nested = [{input-otp = "^1.2.4"}] }"#,
            r#"password = { path = 'C:\', note = '}', input-otp = "^1.2.4" }"#,
            r#"password: { path: 'C:\', note: '}', input-otp: "^1.2.4" }"#,
            r#"password: {note: don't, input-otp: "^1.2.4"}"#,
            r#"password: {note: user's choice, input-otp: "^1.2.4"}"#,
            "password: { # }\n  input-otp: '^1.2.4'\n}",
            r#"password = { note = """a " } b""", input-otp = "^1.2.4" }"#,
            r#"password: { note: 'it\'s }', 'input-otp': '^1.2.4' }"#,
            r#"const password = {note: 'it\'s }', 'input-otp': '^1.2.4'};"#,
            r#"config.password = [{note: 'it\'s }]', 'input-otp': '^1.2.4'}];"#,
            r#"password = ({note: 'it\'s })', 'input-otp': '^1.2.4'});"#,
            "password: { // }\n  'input-otp': '^1.2.4'\n}",
            "password: { /* } */ 'input-otp': '^1.2.4' }",
        ] {
            check_secret_then_dependency(secret);
        }
    }

    #[test]
    fn nested_secrets_in_documentation_still_mask_their_values() {
        for example in [
            "description = '''\npassword = \"\"\"\ninput-otp = '^1.2.4'\n'''",
            "description = '''\npassword:\n  input-otp: '^1.2.4'\n'''",
            "description = '''\n[password]\ninput-otp = '^1.2.4' # '''",
        ] {
            let text = format!("{example}\ninput-otp = '^2.3.4'");
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("^1.2.4"), "{masked}");
                assert!(masked.contains("^2.3.4"), "{masked}");
            }
        }
    }

    #[test]
    fn public_multiline_examples_do_not_change_later_fields() {
        for example in [
            "description = '''\npassword = \"\"\"\n'''",
            "description = \"\"\"\ntoken = '''\n\"\"\"",
            "description = '''\n[password]\n'''",
            "description = '''\npassword = [\n'''",
            "description = '''password = [ '''",
        ] {
            let text = format!("{example}\ninput-otp = '^2.3.4'\notp = '482910'");
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(masked.contains("^2.3.4"), "{masked}");
                assert!(!masked.contains("482910"), "{masked}");
            }
        }
    }

    #[test]
    fn mixed_indentation_keeps_secret_children_protected() {
        for secret in [
            "  password:\n\tinput-otp: '^1.2.4'",
            "  password: |\n\tinput-otp: '^1.2.4'",
            "\tpassword:\n      input-otp: '^1.2.4'",
            "1|  - password:\n2|\tinput-otp: '^1.2.4'",
        ] {
            let text = format!("{secret}\ndependencies:\n    input-otp: '^2.3.4'");
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(stored(&text), expected);
            assert_eq!(captured(&text), expected);
            assert_eq!(file_content(&text, false), expected);
            assert_eq!(model_content(&text), expected);
        }
    }

    #[test]
    fn multiline_secret_values_protect_package_fields() {
        for (start, end) in [
            ("password: |", ""),
            ("token: !!str >- # folded", ""),
            ("password: |2+", ""),
            ("password = \"\"\"", "\"\"\"\n"),
            ("password = \"\"\"prefix\n\\\"\"\"\n[dependencies]", "\"\"\"\n"),
            ("'token' = '''", "'''\n"),
            ("password.note = '''", "'''\n"),
            ("account . \"password\" = \"\"\"", "\"\"\"\n"),
            ("[password]\nmessage = '''\n[dependencies]", "'''\n[dependencies]\n"),
        ] {
            let text = format!("{start}\n  input-otp: \"^1.2.4\"\n{end}widget-otp: \"^2.3.4\"");
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("1.2.4"), "{masked}");
                assert!(masked.contains("2.3.4"), "{masked}");
            }
        }
    }

    #[test]
    fn an_outer_korean_password_label_does_not_consume_the_otp_label() {
        let text = "\u{be44}\u{bc00}\u{bc88}\u{d638}: otp: 482910";
        for masked in [stored(text), captured(text), file_content(text, false), model_content(text)] {
            assert!(!masked.contains("482910"), "{masked}");
        }
    }

    #[test]
    fn yaml_scalar_text_cannot_open_a_multiline_assignment() {
        for secret in [
            "password: |\n  message = \"\"\"\n  input-otp: '^1.2.4'\n",
            "password: >-\n  password = '''\n  input-otp: '^1.2.4'\n",
            "password:\n  note: |\n    message = '''\n    input-otp: '^1.2.4'\n  input-otp: '^1.2.4'\n",
        ] {
            let text = format!("{secret}dependencies:\n  input-otp: '^2.3.4'");
            let (_, body) = text.split_once('\n').unwrap();
            let expected = body.replace("^1.2.4", SECRET);
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(masked.ends_with(&expected), "{masked}");
            }
        }
    }

    #[test]
    fn multiline_children_keep_their_secret_parent_across_a_dedent() {
        for (parent, delimiter) in [
            ("password:\n  message", "\"\"\""),
            ("token:\n  password", "'''"),
            ("password:\n- note", "'''"),
        ] {
            let text = format!(
                "{parent} = {delimiter}\n[dependencies]\ninput-otp = '^1.2.4'\n{delimiter}\nwidget-otp = '^2.3.4'"
            );
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(stored(&text), expected);
            assert_eq!(captured(&text), expected);
            assert_eq!(file_content(&text, false), expected);
            assert_eq!(model_content(&text), expected);
        }
    }

    #[test]
    fn quoted_form_parameters_are_not_dependencies() {
        for text in [
            r#"mode=login;"input-otp": "^1.2.4""#,
            "mode=login; 'auth-token': '1.2.4'",
            r#"mode=login&"input-otp": "^1.2.4""#,
            "https://example.org/?'input-otp': '1.2.4'",
            r#"mode=login;input-otp="^1.2.4""#,
            r#"input-otp="^1.2.4";mode=login"#,
            r#"https://example.org/path?mode=login;auth-token="1.2.4""#,
            "mode=login; input-otp='1.2.4'",
            "input-otp='1.2.4' ; mode=login",
            "mode=login&input-otp='1.2.4'",
        ] {
            for masked in [stored(text), captured(text), file_content(text, false), model_content(text)] {
                assert!(!masked.contains("1.2.4"), "{masked}");
            }
        }
    }

    #[test]
    fn yaml_sequence_indicators_keep_the_enclosing_secret() {
        for secret in [
            "password:\n-\n  input-otp: '^1.2.4'",
            "password:\r\n-  \r\n  input-otp: '^1.2.4'",
            "password:\n- note: first\n-\n  # second\n  input-otp: '^1.2.4'",
            "password:\n-\tinput-otp: '^1.2.4'",
            "config:\n  password:\n  -\n    input-otp: '^1.2.4'",
            "- - password:\n    -\n      input-otp: '^1.2.4'",
        ] {
            let text = format!("{secret}\n-public:\n  input-otp: '^2.3.4'\n  otp: '482910'");
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("^1.2.4"), "{masked}");
                assert!(masked.contains("^2.3.4"), "{masked}");
                assert!(!masked.contains("482910"), "{masked}");
            }
        }
    }

    #[test]
    fn yaml_key_properties_do_not_change_which_children_are_private() {
        for key in [
            "!!str password:",
            "&name 'password':",
            "!!str &name \"pass\\u0077ord\": &config",
            "&name !<tag:yaml.org,2002:str> password: |-",
            "? &name !!str password\n:",
        ] {
            let text = format!(
                "{key}\n  input-otp: '^1.2.4'\n!!str dependencies:\n  input-otp: '^2.3.4'\n  otp: '482910'"
            );
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("^1.2.4"), "{masked}");
                assert!(masked.contains("^2.3.4"), "{masked}");
                assert!(!masked.contains("482910"), "{masked}");
            }
        }
    }

    #[test]
    fn explicit_yaml_keys_protect_only_their_children() {
        for secret in [
            "? password\n:\n  input-otp: '^1.2.4'",
            "?\n  password\n:\n  input-otp: '^1.2.4'",
            "? 'password' # private\n# note\n\n: &config\n  input-otp: '^1.2.4'",
            "? !!str \"pass\\u0077ord\"\n: |-\n  input-otp: '^1.2.4'",
            "- ? password\n  :\n    input-otp: '^1.2.4'",
            "? password # private\n: {input-otp: '^1.2.4'}",
            "title: example\n? 'password' # private\n# note\n: {input-otp: '^1.2.4'}",
        ] {
            let text = format!("{secret}\n? dependencies\n:\n  input-otp: '^2.3.4'");
            for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                assert!(!masked.contains("^1.2.4"), "{masked}");
                assert!(masked.contains("^2.3.4"), "{masked}");
            }
        }
    }

    #[test]
    fn secret_sections_protect_versions_until_the_next_sibling() {
        for (protected, public) in [
            ("password:\n  input-otp: \"^1.2.4\"\n", "dependencies:\n  input-otp: \"^1.2.4\""),
            ("\"pass\\u0077ord\":\n  input-otp: \"^1.2.4\"\n", "\"depend\\u0065ncies\":\n  input-otp: \"^1.2.4\""),
            ("[\"pass\\u0077ord\"]\ninput-otp = \"^1.2.4\"\n", "[\"depend\\u0065ncies\"]\ninput-otp = \"^1.2.4\""),
            ("- password:\n    input-otp: \"^1.2.4\"\n", "  dependencies:\n    input-otp: \"^1.2.4\""),
            ("1|password:\n2|- input-otp: '1.2.4'\n", "3|dependencies:\n4|  input-otp: '1.2.4'"),
            ("'password': &credentials # private\n  # note\n  nested:\n    'auth-token': '1.2.4'\n",
             "dependencies:\n  'auth-token': '1.2.4'"),
            ("[password]\ninput-otp = \"^1.2.4\"\n", "[dependencies]\ninput-otp = \"^1.2.4\""),
            ("[[account.password]] # private\nwidget-token = '1.2.4'\n",
             "[dev-dependencies]\nwidget-token = '1.2.4'"),
        ] {
            let text = format!("{protected}{public}");
            let masked = protected.replace("^1.2.4", SECRET).replace("1.2.4", SECRET);
            let expected = format!("{masked}{public}");
            assert_eq!(model_content(&text), expected);
            assert_eq!(file_content(&text, false), expected);
            assert_eq!(captured(&text), expected);
        }
    }

    #[test]
    fn a_code_label_in_prose_still_respects_enclosing_secrets() {
        let text = r#"password: {input-otp: "^1.2.4" in use}"#;
        let expected = text.replace("^1.2.4", SECRET);
        assert_eq!(model_content(text), expected);
        assert_eq!(file_content(text, false), expected);
        assert_eq!(captured(text), expected);
    }

    #[test]
    fn dotted_toml_keys_protect_inline_children() {
        for text in [
            r#"password.note = { input-otp = "^1.2.4" }"#,
            r#"verification.code = { input-otp = "^1.2.4" }"#,
            r#"user . password . note = [{ input-otp = "^1.2.4" }]"#,
            r#"user."pass\u0077ord".'child name' = { auth-token = "^1.2.4" }"#,
            r#"'password' . input-otp = "^1.2.4""#,
        ] {
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(stored(text), expected);
            assert_eq!(captured(text), expected);
            assert_eq!(file_content(text, false), expected);
            assert_eq!(model_content(text), expected);
        }
        for public in [
            r#"workspace.dependencies = { input-otp = "^1.2.4" }"#,
            r#""workspace" . "dependencies" = { input-otp = "^1.2.4" }"#,
        ] {
            assert_eq!(model_content(public), public);
        }
    }

    #[test]
    fn yaml_properties_do_not_hide_the_owner_of_a_flow_collection() {
        for (marks, collection) in [
            ("&credentials", r#"{input-otp: "^1.2.4"}"#),
            ("!!map", r#"{"input-otp": "^1.2.4"}"#),
            ("&credentials !!seq", r#"[{'auth-token': '^1.2.4'}]"#),
            ("!<tag:yaml.org,2002:map> &credentials", r#"{"input-otp": "^1.2.4"}"#),
        ] {
            for (key, expected) in [("password", SECRET), ("dependencies", "^1.2.4")] {
                let text = format!("{key}: {marks} {collection}");
                let expected = collection.replace("^1.2.4", expected);
                for masked in [stored(&text), captured(&text), file_content(&text, false), model_content(&text)] {
                    assert!(masked.ends_with(&expected), "{masked}");
                }
            }
        }
    }

    #[test]
    fn secret_containers_protect_versions_before_decoding() {
        for text in [
            r#"{"password":{"input-otp":"^1.2.4","input-otp":null}}"#,
            r#"{"password":{"input-otp":"^1.2.4""#,
            r#"{'password': {'input-otp': '^1.2.4'}}"#,
            r#"{"pass\u0077ord":[{"input-otp":"^1.2.4"}]}"#,
            r#"{password: {input-otp: "^1.2.4"}}"#,
        ] {
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(stored(text), expected);
            assert_eq!(captured(text), expected);
            assert_eq!(file_content(text, false), expected);
            assert_eq!(model_content(text), expected);
            assert!(would_mask(text));
        }
        for text in [
            r#"{"password":{"input\u002dotp":"^1.2.4","input-otp":null}}"#,
            r#"{"password":{"auth\u002dtoken":"^1.2.4""#,
        ] {
            let expected = text.replace("^1.2.4", SECRET);
            assert_eq!(model_content(text), expected);
            assert_eq!(file_content(text, false), expected);
            assert!(would_mask(text));
        }
        let mixed = r#"{"token":{"input-otp":"~1.2.4","label":"items-left","count":1234}}"#;
        assert_eq!(stored(mixed), mixed);
        let adjacent = r#"{"password":{},"dependencies":{"input-otp":"^1.2.4"}}"#;
        assert_eq!(model_content(adjacent), adjacent);
    }

    #[test]
    fn a_dependency_version_only_belongs_to_its_own_field() {
        let counts = r#"{"token":{"count":1234,"label":"items-left"}}"#;
        assert_eq!(stored(counts), counts);
        let source = serde_json::json!({
            "dependencies": {"input-otp": "^1.2.4", "auth-token": ">=2.3.1-beta.1"},
            "otp": "482910",
            "password": {"input-otp": "^1.2.4"},
            "auth-token": ["1.2.4"],
        });
        let expected = serde_json::json!({
            "dependencies": {"input-otp": "^1.2.4", "auth-token": ">=2.3.1-beta.1"},
            "otp": SECRET,
            "password": {"input-otp": SECRET},
            "auth-token": [SECRET],
        });
        assert_eq!(captured_json(&source), expected);
        assert_eq!(stored_json(&source), expected);
        assert_eq!(model_content(&source.to_string()), expected.to_string());
        assert_eq!(file_content(&source.to_string(), false), expected.to_string());
        assert_eq!(card("'input-otp': '^1.2.4'", &["^1.2.4".into()]), format!("'input-otp': '{SECRET}'"));
    }

    #[test]
    fn a_labelled_sign_in_code_is_masked_and_the_work_text_around_it_stays() {
        let cases = [
            ("Amount: 1,250,000 KRW, Date: 2026-12-31, OTP: 482913, Ref: INV-2026-0412", "Amount: 1,250,000 KRW, Date: 2026-12-31, OTP: {S}, Ref: INV-2026-0412"),
            ("Order total: 89,000원 / 인증번호 482913 / 배송 12월 20일", "Order total: 89,000원 / 인증번호 {S} / 배송 12월 20일"),
            ("Your verification code is 482913.", "Your verification code is {S}."),
            ("one-time code: 4829AB", "one-time code: {S}"),
            ("2FA code: 482913", "2FA code: {S}"),
            ("인증번호는 482913입니다.", "인증번호는 {S}입니다."),
            ("보안코드: 4821", "보안코드: {S}"),
            ("passcode: 0000", "passcode: {S}"),
            (r#"{"amount":1250000,"due":"2026-12-31","otp":"482913"}"#, r#"{"amount":1250000,"due":"2026-12-31","otp":"{S}"}"#),
            (r#"{"verificationCode":"482913"}"#, r#"{"verificationCode":"{S}"}"#),
            ("amount=5000&one_time_code=482913&date=2026-12-31", "amount=5000&one_time_code={S}&date=2026-12-31"),
            // A Hangul letter touching the label or the value is not part of either word.
            ("Your verification code is 482913야.", "Your verification code is {S}야."),
            ("일회용otp 482913", "일회용otp {S}"),
        ];
        let kept = [
            "Booking confirmation code: ABC123, flight KE017 on 2026-12-20.",
            "예약 확인번호: R12345678",
            "카드 승인번호: 30012345, 금액 1,250,000원",
            "인증번호 6자리를 입력하세요",
            "OTP is enabled for the team account.",
            "otp: enabled",
            "The security code review is on 12/20.",
            "error code: 4041", "promo code: SAVE2026", "zip code: 06236", "code: 482913",
            "hotpot 1234",
        ];
        for sf in [false, true] {
            for (input, exp) in cases {
                assert_eq!(file_content(input, sf), exp.replace("{S}", SECRET), "sf={sf} {input}");
            }
            for text in kept { assert_eq!(file_content(text, sf), text, "sf={sf} {text}"); }
        }
        assert_eq!(file_content("OTP_CODE=482913\n", true), format!("OTP_CODE={SECRET}\n"));
    }

    /// The engine waits a bounded time for a long output's mask and keeps nothing when it does not come, so
    /// one letter beyond ASCII must not move the masking of the whole text off its fast path.
    #[test]
    fn a_long_text_masks_as_fast_with_a_letter_beyond_ascii() {
        let count: String = (1..=100_000).map(|i| format!("{i}\n")).collect();
        let fastest = |text: &str| (0..3).map(|_| { let at = std::time::Instant::now(); file_content(text, false); at.elapsed() }).min().unwrap();
        let (ascii, hangul) = (fastest(&format!("a\n{count}")), fastest(&format!("한\n{count}")));
        assert!(hangul < ascii * 5, "ascii {ascii:?}, hangul {hangul:?}");
    }

    #[test]
    fn a_link_query_value_is_masked_only_when_its_name_or_value_says_secret() {
        let cases = [
            ("https://x.test/a?key=apples&code=KR&lang=en", "https://x.test/a?key=apples&code=KR&lang=en"),
            ("https://x.test/a?key=apples%20and%20pears", "https://x.test/a?key=apples%20and%20pears"),
            ("https://x.test/a?session=abc", "https://x.test/a?session=abc"),
            ("https://x.test/a?%6bey=apples", "https://x.test/a?%6bey=apples"),
            ("https://x.test/a?key=kJ8x2LpQ9zWm&code=4%2F0AX4XfWhq", "https://x.test/a?key=***&code=***"),
            ("https://x.test/a?session=a1B2c3D4e5#top", "https://x.test/a?session=***#top"),
            ("https://x.test/a?%6bey=kJ8x2LpQ9zWm", "https://x.test/a?%6bey=***"),
            ("https://x.test/a?token=1&password=letmein", "https://x.test/a?token=***&password=***"),
            ("https://x.test/a?access-token=abc", "https://x.test/a?access-token=***"),
        ];
        for (input, exp) in cases {
            assert_eq!(url_credentials(input), exp, "{input}");
        }
    }

    #[test]
    fn a_mib_line_of_bars_is_read_within_two_seconds() {
        let mut line = "ab|".repeat((1024_usize * 1024).div_ceil(3));
        line.push('&');
        let started = std::time::Instant::now();
        let read = file_content(&line, false);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(read, line);

        // Include `=` so `form_fields` cannot skip the `|` boundary scan via an `=` check.
        let mut with_eq = line;
        with_eq.push_str("a=1&b=2");
        let started = std::time::Instant::now();
        let read = file_content(&with_eq, false);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert_eq!(read, with_eq);
    }

    #[test]
    fn a_key_that_a_hyphen_joins_to_a_word_is_masked_in_logs_errors_and_tool_output() {
        // Joined here so that no line of this file has the form of a key.
        let random = "q7Rk2Zp9Lw4Xv8Bn3Td6";
        for (prefix, body) in [
            ("sk-", format!("proj-{random}_{random}")),
            ("sk-", "abcdefghij0123456789".to_owned()),
            ("ghp_", random.to_owned()),
            ("github_pat_", format!("{random}_{random}")),
            // No ordinary name holds these prefixes, so what follows them is not judged.
            ("glpat-", "Vr7uUsv-xBClA81-QzD1".to_owned()),
            ("AKIA", "QWERTYUIOPASDFGH".to_owned()),
            ("SG.", random.to_owned()),
            ("npm_", random.to_owned()),
            ("fc-", "3f3d166b3507302c73e73bd519eb98cc".to_owned()),
            ("am_", random.to_owned()),
        ] {
            let text = format!("open /srv/backup-{prefix}{body}/notes.txt failed");
            let masked = format!("open /srv/backup-«redacted:{prefix}…»/notes.txt failed");
            assert_eq!(file_content(&text, false), masked, "tool output");
            assert_eq!(card(&text, &[]), masked, "log line");
            assert_eq!(stored(&text), masked, "stored error");
            assert_eq!(stored_json(&serde_json::json!({"cause": text})), serde_json::json!({"cause": masked}));
        }
    }

    #[test]
    fn a_name_that_holds_the_letters_of_a_prefix_after_a_hyphen_stays() {
        for text in [
            "docs/risk-management-plan-2026.md",
            "desk-booking-overview and disk-space-report-20241215T101500",
            "locales/messages-sk-translations.json",
            "dist/messages-sk-DfG3kLm9.js",
            "web-sk-SK-messages-2024-01-15",
            "messages-en-SG.properties",
            "app-zh-SG.translation-file.json",
            "run-npm_configuration.log",
            "site-fc-toolbarChunkPrimary",
            "publish-pypi-package-v1beta1",
        ] {
            assert_eq!(file_content(text, true), text);
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn a_joined_key_inside_a_longer_secret_leaves_no_part_of_it() {
        let key = ["-ghp", "_q7Rk2Zp9Lw4X"].concat();
        // Put the joined key inside a valid base64url signature.
        let jwt = ["eyJ", "hbGciOiJIUzI1NiJ9.e30.YWJj", &key, "AAA"].concat();
        let bot = ["110201543", ":AAHdqTcvCH1vGWJ", &key].concat();
        for text in [file_content(&jwt, false), stored(&jwt)] {
            assert_eq!(text, SECRET);
        }
        for text in [file_content(&bot, false), stored(&bot)] {
            assert_eq!(text, format!("110201543:{SECRET}"));
        }
    }

    /// Every prefix in these lines follows a hyphen and goes on as a name, so judging each one to its end takes minutes.
    #[test]
    fn a_mib_line_of_joined_prefixes_is_read_within_two_seconds() {
        for unit in ["a-sk-", "a-sk-b-pypi-c.d-fal_e"] {
            let line = unit.repeat(1024 * 1024 / unit.len());
            let started = std::time::Instant::now();
            let read = file_content(&line, false);
            assert!(started.elapsed() < std::time::Duration::from_secs(2), "{unit}: {:?}", started.elapsed());
            assert_eq!(read, line);
        }
    }

    #[test]
    fn the_shapes_of_more_providers_are_masked_whole() {
        // Joined here so that no line of this file has the form of a key.
        let (short, random) = ("q7Rk2Zp9Lw4Xv8Bn3Td6Yc", "q7Rk2Zp9Lw4Xv8Bn3Td6Yc5Hs1Mf0Jg8Ea2Uo4Ki9Pq3");
        for (prefix, body) in [
            ("SG.", format!("{short}.{random}")),
            ("ASIA", "Q7RK2ZP9LW4XV8BN".to_owned()),
            ("rk_test_", short.to_owned()),
            ("whsec_", short.to_owned()),
            ("GHP_", random[..36].to_owned()),
            ("GITHUB_PAT_", format!("{short}_{random}")),
        ] {
            for before in ["use ", "/srv/", "backup-"] {
                let text = format!("{before}{prefix}{body} now");
                let masked = format!("{before}«redacted:{prefix}…» now");
                assert_eq!(file_content(&text, false), masked);
                assert_eq!(stored(&text), masked);
            }
        }
        // A field's rule hides both parts of a pair, and still does.
        assert_eq!(file_content(&["key: ASIA", "Q7RK2ZP9LW4XV8BN:q7Rk2Zp9"].concat(), false), format!("key: {SECRET}"));
        // The second part ends where another secret begins.
        assert_eq!(file_content(&format!("SG.{short}.{random} password: hunter2"), false), format!("«redacted:SG.…» password: {SECRET}"));
        for text in [
            "GITHUB_PAT_FOR_RELEASES=1 and GHS_CONFIGURATION",
            "ASIA-PACIFIC and ASIAPACIFIC offices",
            "messages-en-SG.translations-of-the-settings.properties",
            "whsec_ and rk_test_ keys",
        ] {
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn a_bearer_token_outside_of_a_header_is_masked_and_ordinary_text_stays() {
        let token = ["q7Rk2Zp9Lw4Xv8Bn", "3Td6Yc5Hs1Mf.0Jg8/Ea2+Uo4=="].concat();
        for (text, masked) in [
            (format!("sent Bearer {token}, then waited"), "sent Bearer {S}, then waited"),
            (format!("{{\"Authorization\": \"bearer {token}\"}}"), "{\"Authorization\": \"bearer {S}\"}"),
            (format!("The bearer {token}."), "The bearer {S}."),
        ] {
            assert_eq!(file_content(&text, false), masked.replace("{S}", SECRET));
        }
        for text in [
            "bearer authentication-and-authorization/middleware.rs",
            "A bearer token-verification-and-signing step, since 2026-12-26.",
            "Bearer $ACCESS_TOKEN and Bearer <token>",
        ] {
            assert_eq!(stored(text), text);
        }
    }

    #[test]
    fn prefixed_preserves_labels_and_token_boundaries() {
        let sk_live = format!("sk_live_{}", "a".repeat(12));
        let sk_under = format!("sk_live_{}_tail", "a".repeat(5));
        let am_key = format!("am_{}", "A".repeat(20));
        let cases = [
            (sk_live.as_str(), "«redacted:sk_live_…»"),
            (sk_under.as_str(), "«redacted:sk_live_…»"),
            ("am_example_identifier_123456", "am_example_identifier_123456"),
            (am_key.as_str(), "«redacted:am_…»"),
            ("task-a.sk-abcdefghij0123456789", "task-a.«redacted:sk-…»"),
            ("x_sk-abcdefghij0123456789", "x_sk-abcdefghij0123456789"),
            ("한sk-abcdefghij0123456789야", "한«redacted:sk-…»야"),
        ];
        for (input, expected) in cases {
            assert_eq!(file_content(input, false), expected, "{input}");
        }
        let tail_secret = format!("{}&a=1&password=hunter2", "ab|".repeat(1000));
        assert_eq!(
            file_content(&tail_secret, false),
            format!("{}&a=1&password={SECRET}", "ab|".repeat(1000))
        );
        let tail_key = format!("{}sk-abcdefghij0123456789", "ab|".repeat(1000));
        assert_eq!(
            file_content(&tail_key, false),
            format!("{}«redacted:sk-…»", "ab|".repeat(1000))
        );
    }
}
