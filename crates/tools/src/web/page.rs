// SPDX-License-Identifier: AGPL-3.0-only
//! Turn a page into text. This reads tags only well enough to drop them. The
//! result goes to a model as untrusted text and is never shown as markup.

pub struct Hit {
    pub title: String,
    pub url: String,
    pub about: String,
}

/// One step through markup: the text before a tag, then the tag's inside.
struct Tags<'a>(&'a str);

impl<'a> Iterator for Tags<'a> {
    type Item = (&'a str, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let mut from = 0;
        // A lone `<` in text starts no tag.
        let open = loop {
            let Some(at) = self.0[from..].find('<').map(|at| at + from) else {
                return Some((std::mem::take(&mut self.0), ""));
            };
            let next = self.0.as_bytes().get(at + 1);
            if next.is_some_and(|b| b.is_ascii_alphabetic() || b"/!?".contains(b)) {
                break at;
            }
            from = at + 1;
        };
        let (text, rest) = self.0.split_at(open);
        let (inside, after) = if let Some(comment) = rest.strip_prefix("<!--") {
            ("", comment.split_once("-->").map_or("", |(_, after)| after))
        } else {
            let end = tag_end(rest);
            (rest[1..end].trim_end_matches('>'), &rest[end..])
        };
        self.0 = after;
        Some((text, inside))
    }
}

/// The end of the tag at the start of `text`, past any `>` in a quoted value.
fn tag_end(text: &str) -> usize {
    let mut quote = None;
    for (at, byte) in text.bytes().enumerate() {
        match (quote, byte) {
            (None, b'>') => return at + 1,
            // Quotes only open a value after `=`. Stray ones are common.
            (None, b'"' | b'\'') if text[..at].trim_end().ends_with('=') => quote = Some(byte),
            (Some(open), _) if open == byte => quote = None,
            _ => {}
        }
    }
    text.len()
}

fn name(tag: &str) -> String {
    tag.trim_start_matches('/')
        .split(|c: char| c.is_whitespace() || c == '/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// Skip to the end tag of an element whose content is not text.
fn skip<'a>(rest: &'a str, element: &str) -> &'a str {
    let mut from = 0;
    while let Some(at) = rest[from..].find("</").map(|at| at + from) {
        let end = rest.as_bytes().get(at + 2..at + 2 + element.len());
        if end.is_some_and(|name| name.eq_ignore_ascii_case(element.as_bytes())) {
            return &rest[at..];
        }
        from = at + 2;
    }
    ""
}

pub fn text(html: &str) -> String {
    let mut out = String::new();
    let mut pre = 0_usize;
    let mut tags = Tags(html);
    while let Some((words, tag)) = tags.next() {
        push(&mut out, &unescape(words), pre > 0);
        let element = name(tag);
        let closes = tag.starts_with('/');
        match element.as_str() {
            "script" | "style" | "noscript" | "svg" | "nav" | "template" | "title"
                if !closes && !tag.ends_with('/') =>
            {
                tags.0 = skip(tags.0, &element);
            }
            "pre" => {
                pre = if closes {
                    pre.saturating_sub(1)
                } else {
                    pre + 1
                };
                newline(&mut out);
            }
            "li" if !closes => {
                newline(&mut out);
                out.push_str("- ");
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                newline(&mut out);
                if !closes {
                    let level = usize::from(element.as_bytes()[1] - b'0');
                    out.push('\n');
                    out.push_str(&"#".repeat(level));
                    out.push(' ');
                }
            }
            "td" | "th" if closes => out.push('\t'),
            "p" | "div" | "br" | "tr" | "table" | "ul" | "ol" | "dl" | "dt" | "dd" | "section"
            | "article" | "header" | "footer" | "main" | "aside" | "blockquote" | "hr" | "li"
            | "figure" | "form" | "option" => newline(&mut out),
            _ => {}
        }
    }
    // Decoration can leave long runs of lines without words.
    let mut tidy = String::with_capacity(out.len());
    let mut blank = true;
    for line in out.lines().map(str::trim_end) {
        if !line.is_empty() || !blank {
            tidy.push_str(line);
            tidy.push('\n');
        }
        blank = line.is_empty();
    }
    tidy
}

fn newline(out: &mut String) {
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
}

fn push(out: &mut String, words: &str, keep: bool) {
    if keep {
        out.push_str(words);
        return;
    }
    for ch in words.chars() {
        if !ch.is_whitespace() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
    }
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let known = rest
            .bytes()
            .take(12)
            .position(|b| b == b';')
            .and_then(|end| Some((entity(&rest[1..end])?, end + 1)));
        let (ch, used) = known.unwrap_or(('&', 1));
        out.push(ch);
        rest = &rest[used..];
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    if let Some(number) = name.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => number.parse(),
        };
        return code.ok().and_then(char::from_u32);
    }
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "rarr" => '→',
        "larr" => '←',
        "copy" => '©',
        "para" => '¶',
        "middot" => '·',
        "times" => '×',
        _ => return None,
    })
}

/// One line of at most `limit` characters.
pub fn short(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(limit) {
        Some((at, _)) => format!("{}…", &line[..at]),
        None => line,
    }
}

/// `None` for anything but the documented reply.
pub fn json_results(body: &str) -> Option<Vec<Hit>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let field =
        |hit: &serde_json::Value, name: &str| hit[name].as_str().unwrap_or_default().to_owned();
    Some(
        value["results"]
            .as_array()?
            .iter()
            .map(|hit| Hit {
                title: field(hit, "title"),
                url: field(hit, "url"),
                about: field(hit, "content"),
            })
            .filter(|hit| !hit.url.is_empty())
            .collect(),
    )
}

/// `None` if the page is a challenge instead of a result list.
pub fn html_results(body: &str) -> Option<Vec<Hit>> {
    let mut hits: Vec<Hit> = Vec::new();
    // The part being read, and the text collected for it so far.
    let mut part: Option<(&str, String)> = None;
    let mut listed = false;
    for (words, tag) in Tags(body) {
        if let Some((_, text)) = &mut part {
            text.push_str(&unescape(words));
        }
        if tag == "/a"
            && let Some((class, text)) = part.take()
            && let Some(hit) = hits.last_mut()
        {
            match class {
                "result__a" => hit.title = text,
                _ => hit.about = text,
            }
        }
        let class = attribute(tag, "class").unwrap_or_default();
        listed |= class
            .split_whitespace()
            .any(|c| matches!(c, "results" | "no-results" | "result--no-result"));
        if name(tag) != "a" || tag.starts_with('/') {
            continue;
        }
        if class == "result__a" {
            let url = attribute(tag, "href").and_then(|href| target(&unescape(href)));
            // An advertisement leads to the search service itself.
            if let Some(url) = url {
                hits.push(Hit {
                    title: String::new(),
                    url,
                    about: String::new(),
                });
                part = Some(("result__a", String::new()));
            }
        } else if class == "result__snippet" && hits.last().is_some_and(|hit| hit.about.is_empty())
        {
            part = Some(("result__snippet", String::new()));
        }
    }
    (listed || !hits.is_empty()).then_some(hits)
}

fn attribute<'a>(tag: &'a str, wanted: &str) -> Option<&'a str> {
    let at = tag.find(&format!(" {wanted}=\""))? + wanted.len() + 3;
    tag[at..].split('"').next()
}

/// The address behind the service's redirect link.
fn target(href: &str) -> Option<String> {
    let url = match href.split_once("uddg=") {
        Some((_, rest)) => decode(rest.split('&').next()?),
        None => href.to_owned(),
    };
    let host = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    (!host.starts_with("duckduckgo.com/")).then_some(url)
}

fn decode(text: &str) -> String {
    let mut out = Vec::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'%')
            .then(|| text.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_keeps_headings_lists_and_code_but_no_scripts() {
        let html = "<!DOCTYPE html><html><head><title>T</title><style>p{}</style></head><body>\
            <nav><a href='/'>Home</a></nav><!-- <p>hidden</p> -->\
            <h2 id=\"a>b\">Use  it</h2><p>If a &lt; b &amp;&amp; 1 < 2,\n call <code>go()</code>.</p>\
            <script>if (a</b/) alert('no')</script><ul><li>one<li>two &#x2014; &bogus;</ul>\
            <pre>fn main() {\n    go();\n}</pre><svg><text>no</text></svg></body></html>";
        assert_eq!(
            text(html),
            "## Use it\nIf a < b && 1 < 2, call go().\n- one\n- two — &bogus;\nfn main() {\n    go();\n}\n"
        );
    }

    #[test]
    fn broken_markup_never_panics() {
        let whole = "<a href=\"한<b>&#xffffffff;&한;<script>한</script <!-- <p";
        for (at, _) in whole.char_indices() {
            let _ = text(&whole[at..]);
            let _ = text(&whole[..at]);
            let _ = html_results(&whole[at..]);
        }
        assert_eq!(decode("%ED%95%9C%2%zz%"), "한%2%zz%");
    }

    #[test]
    fn results_name_the_page_behind_each_redirect() {
        let html = r#"<div id="links" class="results">
            <a rel="nofollow" class="result__a" href="//duckduckgo.com/y.js?ad=1">Ad</a>
            <a class="result__snippet" href="//duckduckgo.com/y.js?ad=1">Buy</a>
            <a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fdocs.rs%2Fureq%2F&amp;rut=1">ureq - <b>Rust</b></a>
            <a class="result__snippet" href="x"><b>ureq</b>&#x27;s docs</a></div>"#;
        let hits = html_results(html).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].title, "ureq - Rust");
        assert_eq!(hits[0].url, "https://docs.rs/ureq/");
        assert_eq!(hits[0].about, "ureq's docs");
        assert!(html_results("<p>Are you a robot?</p>").is_none());
        assert!(json_results("{}").is_none());
    }
}
