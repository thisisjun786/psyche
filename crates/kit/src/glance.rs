// SPDX-License-Identifier: AGPL-3.0-only
//! What a tool call is about, in a few words for a status line.
//!
//! The journal and a permission question hold the whole call. This is only a
//! label on a screen, so it leaves out whatever could be a credential. Showing
//! too little here never changes what runs.
use serde_json::Value;

/// Characters of a label, with its ellipsis.
const MOST: usize = 48;
/// Letters and digits in a row that read as a key and not as a name.
const OPAQUE: usize = 20;

/// The file, command or task of one call on one line. `None` if the arguments
/// name nothing worth showing.
#[must_use]
pub fn about(tool: &str, args: &str) -> Option<String> {
    if tool == crate::work_list::LIST {
        return crate::work_list::current(args).map(|text| short(&text));
    }
    if tool == "delegate" {
        return psys_runtime::WorkerSpec::parse(args).map(|spec| short(&spec.name));
    }
    let args: Value = serde_json::from_str(args).ok()?;
    let field = |name: &str| args[name].as_str().filter(|text| !text.trim().is_empty());
    let place = || field("path").and_then(path);
    let text = match tool {
        "read" | "write" | "edit" | "ls" => place()?,
        "find" | "grep" => {
            let pattern = open_words(field("pattern")?.split_whitespace())?;
            match place() {
                Some(place) => format!("{pattern} in {place}"),
                None => pattern,
            }
        }
        "shell" => command(field("command")?)?,
        "web_search" => open_words(field("query")?.split_whitespace())?,
        "web_fetch" => address(field("url")?)?,
        _ => return None,
    };
    Some(short(&text)).filter(|text| !text.is_empty())
}

/// One line without characters that could steer a terminal or hide text.
fn short(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    let words: Vec<String> = text
        .split_whitespace()
        .map(|word| word.chars().filter(|c| !hidden(*c)).collect())
        .collect();
    let line = words.join(" ");
    match line.char_indices().nth(MOST) {
        None => line,
        Some(_) => {
            let kept: String = line.chars().take(MOST - 1).collect();
            format!("{}\u{2026}", kept.trim_end())
        }
    }
}

/// A short relative path stays whole. Any other shows its last name.
fn path(path: &str) -> Option<String> {
    let path = path.trim().trim_start_matches("./").trim_end_matches('/');
    if path.is_empty() || path == "." {
        return None;
    }
    if !path.starts_with(['/', '~']) && path.chars().count() <= MOST {
        return Some(path.into());
    }
    path.rsplit('/').next().map(str::to_owned)
}

/// The host and path of an address, without its account or query.
fn address(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let rest = rest.split(['?', '#']).next()?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.rsplit('@').next()?;
    let path = path.trim_end_matches('/');
    if path.is_empty() || private(path) {
        return Some(host.into());
    }
    Some(format!("{host}/{path}"))
}

/// Whether a word could carry a credential.
fn private(word: &str) -> bool {
    const NAMES: [&str; 12] = [
        "token",
        "secret",
        "passw",
        "pass=",
        "key=",
        "apikey",
        "api-key",
        "api_key",
        "authorization",
        "bearer",
        "cookie",
        "credential",
    ];
    let lower = word.to_lowercase();
    // `token.rs` is a file. `--token`, `TOKEN=` and `"token": ` introduce a value.
    let gives = word.starts_with('-') || word.contains(['=', ':']);
    let opaque = |part: &str| {
        part.len() >= OPAQUE
            && part.contains(|c: char| c.is_ascii_digit())
            && part.contains(|c: char| c.is_ascii_alphabetic())
    };
    (gives && NAMES.iter().any(|name| lower.contains(name)))
        || (word.contains("://") && word.contains(['@', '?']))
        || word
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '+'))
            .any(opaque)
}

/// The words up to the first one that may be private.
fn open_words<'a>(words: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut shown = String::new();
    for word in words {
        if private(word) {
            shown.push_str(if shown.is_empty() { "" } else { " \u{2026}" });
            break;
        }
        if !shown.is_empty() {
            shown.push(' ');
        }
        shown.push_str(word);
    }
    (!shown.is_empty()).then_some(shown)
}

/// The words of each command in a line. Quotes, backticks and `$(...)` hold together,
/// so a part of a quoted value is never taken for the next command.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut all = vec![vec![]];
    let mut word = String::new();
    let mut quote = None;
    let mut depth = 0_usize;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        let open = quote.is_none() && depth == 0;
        let ends = open && (matches!(c, ';' | '\n') || (c == '&' && chars.peek() == Some(&'&')));
        if ends || (open && c.is_whitespace()) {
            let last = all.last_mut().expect("a first command");
            if !word.is_empty() {
                last.push(std::mem::take(&mut word));
            }
            if ends {
                all.push(vec![]);
                chars.next_if(|next| c == '&' && *next == '&');
            }
            continue;
        }
        match (c, quote) {
            ('\\', None | Some('"')) => {
                if let Some(next) = chars.next().filter(|next| *next != '\n') {
                    word.extend([c, next]);
                }
                continue;
            }
            (c, Some(q)) if c == q => quote = None,
            ('\'' | '"' | '`', None) => quote = Some(c),
            ('(', None) => depth += 1,
            (')', None) => depth = depth.saturating_sub(1),
            _ => {}
        }
        word.push(c);
    }
    all.last_mut().expect("a first command").push(word);
    for words in &mut all {
        words.retain(|word| !word.is_empty());
    }
    all.retain(|words| !words.is_empty());
    all
}

fn assigns(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The first command that does something, without its environment.
fn command(line: &str) -> Option<String> {
    // Scripts often start with these. They say nothing about the work.
    const SETUP: [&str; 9] = [
        "cd", "set", "export", "unset", "source", ".", "echo", "true", "ulimit",
    ];
    let all: Vec<Vec<String>> = commands(line)
        .into_iter()
        .filter(|words| !words[0].starts_with('#'))
        .map(|words| {
            let mut words = words.into_iter().peekable();
            while words
                .next_if(|word| assigns(word) || matches!(&**word, "env" | "time" | "nohup"))
                .is_some()
            {}
            words.collect()
        })
        .filter(|words: &Vec<String>| !words.is_empty())
        .collect();
    let does = |words: &&Vec<String>| !SETUP.contains(&&*words[0]);
    let words = all.iter().find(does).or_else(|| {
        let plain = |words: &&Vec<String>| matches!(&*words[0], "cd" | "echo");
        all.iter().find(plain)
    })?;
    let program = words[0].rsplit('/').next()?;
    // A shell inside the shell. Show the command it was given.
    if matches!(program, "sh" | "bash" | "zsh")
        && let [_, flags, script, ..] = &words[..]
        && flags.starts_with('-')
        && flags.ends_with('c')
        && let Some(inner) = ['\'', '"']
            .into_iter()
            .find_map(|quote| script.strip_prefix(quote)?.strip_suffix(quote))
    {
        return command(inner);
    }
    // Some programs take an account or a password without naming it.
    let account = |word: &str| match program {
        "curl" | "wget" | "http" => ["-u", "-H", "--user", "--header", "-b", "-d", "--data"]
            .iter()
            .any(|flag| word.starts_with(flag)),
        "mysql" | "mysqldump" | "mariadb" => word.starts_with("-p"),
        "redis-cli" => word == "-a",
        "sshpass" => word.starts_with('-'),
        _ => false,
    };
    let mut hidden = false;
    let shown = words
        .iter()
        // The body of a here-document is not the command.
        .take_while(|word| !word.starts_with("<<"))
        .take_while(|word| {
            hidden = account(word);
            !hidden
        })
        .map(String::as_str);
    let mut shown = open_words(shown)?;
    if hidden {
        shown.push_str(" \u{2026}");
    }
    Some(shown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn shell(command: &str) -> Option<String> {
        about("shell", &json!({ "command": command }).to_string())
    }

    #[test]
    fn a_call_is_named_by_its_file_command_or_task() {
        for (tool, args, shown) in [
            (
                "edit",
                json!({"path":"src/renderer.js","edits":[]}),
                Some("src/renderer.js"),
            ),
            (
                "read",
                json!({"path":"/work/project/src/main.rs"}),
                Some("main.rs"),
            ),
            ("ls", json!({"path":"."}), None),
            ("ls", json!({}), None),
            (
                "grep",
                json!({"pattern":"fn main","path":"src"}),
                Some("fn main in src"),
            ),
            ("find", json!({"pattern":"test"}), Some("test")),
            ("web_search", json!({"query":"rust pty"}), Some("rust pty")),
            (
                "web_fetch",
                json!({"url":"https://me:pw@docs.example/crossterm/?token=abc"}),
                Some("docs.example/crossterm"),
            ),
            (
                "delegate",
                json!({"name":"mapper","task":"Map storage"}),
                Some("mapper"),
            ),
            ("send_mail", json!({"to":"sam"}), None),
        ] {
            assert_eq!(
                about(tool, &args.to_string()).as_deref(),
                shown,
                "{tool} {args}"
            );
        }
        assert_eq!(about("read", "not json"), None);
        let list = |items| about("work_list", &json!({ "items": items }).to_string());
        assert_eq!(
            list(json!([{"text":"Map","done":true},{"text":"Check in\nbrowser","done":false}])),
            Some("2/2 Check in browser".into())
        );
        assert_eq!(list(json!([{"text":"Map","done":true}])), None);
    }

    #[test]
    fn a_command_shows_what_it_does_on_one_short_line() {
        for (command, shown) in [
            ("node --test", "node --test"),
            ("cd /work && set -e; npm run build", "npm run build"),
            ("NODE_ENV=test CI=1 node --test a.js", "node --test a.js"),
            ("# check\ncargo check", "cargo check"),
            ("python3 - <<'EOF'\nprint(1)\nEOF", "python3 -"),
            ("bash -lc 'cd web && npm test'", "npm test"),
            ("git push -u origin main", "git push -u origin main"),
            ("cat src/token.rs", "cat src/token.rs"),
            ("cd web", "cd web"),
            ("a \\\n  b", "a b"),
        ] {
            assert_eq!(shell(command).as_deref(), Some(shown), "{command}");
        }
        let long = shell(&format!("cargo test {}", "word ".repeat(40))).unwrap();
        assert_eq!(long.chars().count(), MOST);
        assert!(long.ends_with('\u{2026}'));
        let odd = shell("printf 'a\u{1b}[2J\u{202e}b'").unwrap();
        assert_eq!(odd, "printf 'a[2Jb'");
        let wide = shell(&"\u{c790}".repeat(80)).unwrap();
        assert_eq!(wide.chars().count(), MOST);
    }

    #[test]
    fn a_credential_never_reaches_the_label() {
        for command in [
            "API_KEY=hunter2 node a.js",
            "NOTE=\"one; hunter2\" node a.js",
            "NOTE=$(printf hunter2 x) node a.js",
            "NOTE=`printf hunter2 x` node a.js",
            "export TOKEN=hunter2",
            "curl -H 'Authorization: Bearer hunter2' https://a.example",
            "curl -u me:hunter2 https://a.example",
            "curl -d hunter2 https://a.example",
            "curl https://me:hunter2@a.example",
            "curl https://a.example?key=hunter2",
            "tool --password hunter2",
            "tool --token=hunter2",
            "docker run -e DB_PASS=hunter2 a",
            "mysql -phunter2 db",
            "sshpass -p hunter2 ssh a",
            "echo hunter2hunter2hunter2a",
            "bash -c 'curl -u me:hunter2 a'",
        ] {
            let shown = shell(command).unwrap_or_default();
            assert!(!shown.contains("hunter2"), "{command}: {shown}");
        }
        assert_eq!(
            shell("tool run --token x").as_deref(),
            Some("tool run \u{2026}")
        );
        assert_eq!(shell("curl -u a:b c").as_deref(), Some("curl \u{2026}"));
        for (tool, field) in [("grep", "pattern"), ("web_search", "query")] {
            let args = json!({field: "ghp_0123456789abcdefghij0123"}).to_string();
            assert_eq!(about(tool, &args), None);
        }
    }
}
