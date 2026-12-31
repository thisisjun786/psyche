// SPDX-License-Identifier: AGPL-3.0-only

//! Turns an answer's Markdown into a small tree for `answer.rs` to lay out.
//!
//! `pulldown-cmark` reads the Markdown. The rules for color spans, dollar signs and
//! bare links are adapted from flowdown, so nothing in an answer changes meaning.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
use std::{borrow::Cow, ops::Range};

/// The levels an answer may nest, its text included.
const DEEPEST: usize = 48;
/// The most bytes read to find the end of a span's words and of its attribute list.
const SPAN_WORDS: usize = 300;
const SPAN_LIST: usize = 256;
/// The most bytes read to find the end of a footnote's label.
const NOTE_LABEL: usize = 256;
const HUES: [&str; 9] = [
    "red", "orange", "yellow", "green", "teal", "blue", "purple", "pink", "gray",
];

#[derive(Debug, PartialEq)]
pub(crate) enum Kind {
    /// The document, or one footnote's content.
    Blocks,
    Paragraph,
    Heading,
    Quote,
    Footnotes,
    List {
        start: Option<u64>,
        tight: bool,
    },
    Item(Option<bool>),
    Code {
        info: String,
        text: String,
    },
    /// Raw HTML or a formula standing as a block.
    Literal(String),
    Rule,
    Table(Vec<Alignment>),
    Row,
    /// A table cell or inline formatting that adds no text.
    Span,
    Strong,
    Strike,
    Link {
        dest: String,
        title: String,
    },
    Text(String),
    /// Code inside a line.
    Verbatim(String),
    /// A footnote reference that has no number yet.
    Reference(String),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Node {
    pub(crate) kind: Kind,
    pub(crate) children: Vec<Node>,
}

impl Node {
    fn new(kind: Kind) -> Self {
        let children = Vec::new();
        Self { kind, children }
    }
}

/// Reads `text`, or returns `None` when it nests too deeply to lay out.
pub(crate) fn parse(text: &str) -> Option<Node> {
    // Logic blocks and reply forms stay ordinary Markdown, colors and formulas included.
    let plain = text.contains("{#") || text.contains("[!");
    let mut options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS;
    let mut text = Cow::Borrowed(text);
    if text.contains("\r\n") {
        text = text.replace("\r\n", "\n").into();
    }
    if !plain {
        options |= Options::ENABLE_MATH;
        if let Some(fenced) = fence_formulas(&text, options) {
            text = fenced.into();
        }
    }
    let mut added = Vec::new();
    if let Some((escaped, escapes)) = escape_literals(&text, options) {
        text = escaped.into();
        added = escapes;
    }
    let events: Vec<_> = events(&text, options).collect();
    let mut markers = if plain {
        Vec::new()
    } else {
        color_markers(&text, &events)
    };
    markers.append(&mut added);
    markers.sort_by_key(|marker| marker.start);
    Tree::new(&text, &markers, !plain).read(events)
}

/// The parser's events, each with where it stands in `text`. With tabs and wide
/// characters, the parser can report places inside a character.
fn events(text: &str, options: Options) -> impl Iterator<Item = (Event<'_>, Range<usize>)> {
    let place = |at| text.floor_char_boundary(at);
    Parser::new_ext(text, options)
        .into_offset_iter()
        .map(move |(event, range)| (event, place(range.start)..place(range.end)))
}

struct Tree<'a> {
    text: &'a str,
    markers: &'a [Range<usize>],
    math: bool,
    open: Vec<Node>,
    notes: Vec<(String, Option<Node>)>,
}

impl<'a> Tree<'a> {
    fn new(text: &'a str, markers: &'a [Range<usize>], math: bool) -> Self {
        Self {
            text,
            markers,
            math,
            open: vec![Node::new(Kind::Blocks)],
            notes: Vec::new(),
        }
    }

    fn read(mut self, events: Vec<(Event<'_>, Range<usize>)>) -> Option<Node> {
        let mut labels = Vec::new();
        for (event, range) in events {
            match event {
                Event::Start(tag) => {
                    if let Tag::FootnoteDefinition(label) = &tag {
                        labels.push(label.to_lowercase());
                    }
                    self.start(tag, &range);
                }
                Event::End(end) => {
                    let container = matches!(
                        end,
                        TagEnd::Item | TagEnd::FootnoteDefinition | TagEnd::BlockQuote(_)
                    );
                    if container {
                        self.end_loose_text();
                    }
                    if let Some(mut node) = self.open.pop() {
                        // A block cut off by the end of the text has no last line break.
                        if let Kind::Code { text, .. } = &mut node.kind
                            && !text.is_empty()
                            && !text.ends_with('\n')
                        {
                            text.push('\n');
                        }
                        match labels.pop_if(|_| end == TagEnd::FootnoteDefinition) {
                            Some(label) => self.notes.push((label, Some(node))),
                            None => self.attach(node),
                        }
                    }
                }
                Event::Text(text) => {
                    if let Some(Kind::Code { text: code, .. } | Kind::Literal(code)) = self.top() {
                        code.push_str(&text);
                    } else {
                        let shown = without(&text, &range, self.text, self.markers);
                        self.inline(Kind::Text(shown));
                    }
                }
                Event::Html(html) => match self.top() {
                    Some(Kind::Literal(text)) => text.push_str(&html),
                    _ => self.inline(Kind::Text(html.into_string())),
                },
                Event::Code(text) => {
                    let shown = self.code(&text, &range);
                    self.inline(Kind::Verbatim(shown));
                }
                Event::InlineHtml(html) => self.inline(Kind::Text(html.into_string())),
                Event::InlineMath(text) => {
                    let formula = opens_formula(self.text, &range)
                        && closes_formula(self.text.as_bytes(), &range);
                    let shown = if formula {
                        let inner = range.start + 1..range.end - 1;
                        join_lines(&without(&text, &inner, self.text, self.markers))
                    } else {
                        let source = &self.text[range.clone()];
                        without(source, &range, self.text, self.markers)
                    };
                    self.inline(Kind::Text(shown));
                }
                Event::DisplayMath(text) => self.inline(Kind::Text(join_lines(&text))),
                Event::FootnoteReference(label) => {
                    self.inline(Kind::Reference(label.to_lowercase()));
                }
                Event::SoftBreak => self.inline(Kind::Text(" ".into())),
                Event::HardBreak => self.inline(Kind::Text("\n".into())),
                Event::Rule => {
                    self.block(range.start);
                    self.attach(Node::new(Kind::Rule));
                }
                Event::TaskListMarker(done) => {
                    let item = self.open.iter_mut().rev();
                    let mut kinds = item.map(|node| &mut node.kind);
                    if let Some(Kind::Item(task)) = kinds.find(|k| matches!(k, Kind::Item(_))) {
                        *task = Some(done);
                    }
                }
            }
            if self.open.len() >= DEEPEST {
                return None;
            }
        }
        let root = self.open.pop()?;
        Some(number_notes(root, self.notes))
    }

    fn top(&mut self) -> Option<&mut Kind> {
        self.open.last_mut().map(|node| &mut node.kind)
    }

    fn attach(&mut self, node: Node) {
        if let Some(parent) = self.open.last_mut() {
            parent.children.push(node);
        }
    }

    fn start(&mut self, tag: Tag<'_>, range: &Range<usize>) {
        let kind = match tag {
            Tag::Emphasis
            | Tag::Strong
            | Tag::Strikethrough
            | Tag::Superscript
            | Tag::Subscript
            | Tag::Link { .. }
            | Tag::Image { .. } => {
                self.open_loose_text();
                match tag {
                    Tag::Strikethrough => Kind::Strike,
                    Tag::Strong => Kind::Strong,
                    Tag::Link {
                        link_type,
                        dest_url,
                        title,
                        ..
                    }
                    | Tag::Image {
                        link_type,
                        dest_url,
                        title,
                        ..
                    } => {
                        let scheme = if link_type == LinkType::Email {
                            "mailto:"
                        } else {
                            ""
                        };
                        Kind::Link {
                            dest: format!("{scheme}{dest_url}"),
                            title: title.into_string(),
                        }
                    }
                    _ => Kind::Span,
                }
            }
            Tag::TableCell => Kind::Span,
            Tag::TableHead | Tag::TableRow => Kind::Row,
            tag => {
                if matches!(tag, Tag::Paragraph) && matches!(self.top(), Some(Kind::Item(_))) {
                    self.loosen();
                }
                self.block(range.start);
                match tag {
                    Tag::Paragraph => Kind::Paragraph,
                    Tag::Heading { .. } => Kind::Heading,
                    Tag::BlockQuote(_) => Kind::Quote,
                    Tag::CodeBlock(CodeBlockKind::Fenced(info)) => {
                        if self.math && info.split_ascii_whitespace().next() == Some("math") {
                            Kind::Literal(String::new())
                        } else {
                            Kind::Code {
                                info: info.into_string(),
                                text: String::new(),
                            }
                        }
                    }
                    Tag::CodeBlock(CodeBlockKind::Indented) => Kind::Code {
                        info: String::new(),
                        text: String::new(),
                    },
                    Tag::HtmlBlock => Kind::Literal(String::new()),
                    Tag::List(start) => Kind::List { start, tight: true },
                    Tag::Item => Kind::Item(None),
                    Tag::Table(aligns) => Kind::Table(aligns),
                    // Footnotes and block extensions that are not enabled.
                    _ => Kind::Blocks,
                }
            }
        };
        self.open.push(Node::new(kind));
    }

    /// A code span's text. The parser keeps the block's indent on the lines after the first.
    fn code(&self, text: &str, range: &Range<usize>) -> String {
        let source = &self.text[range.clone()];
        if !source.contains('\n') {
            return text.into();
        }
        let quoted = self.open.iter().any(|n| n.kind == Kind::Quote);
        let lines = source.trim_matches('`').split('\n').enumerate();
        let lines = lines.map(|(index, line)| match index {
            0 => line,
            _ if quoted => line.trim_start_matches([' ', '\t', '>']),
            _ => line,
        });
        join_lines(&lines.collect::<Vec<_>>().join("\n"))
    }

    /// Prepares for a block at `start`. A blank line before it makes its list loose.
    fn block(&mut self, start: usize) {
        self.end_loose_text();
        let Some(parent) = self.open.last() else {
            return;
        };
        let listed = matches!(parent.kind, Kind::List { .. } | Kind::Item(_));
        if listed && !parent.children.is_empty() {
            let before = &self.text[..start];
            let content = before.trim_end_matches([' ', '\t', '\r', '\n', '>']);
            let quotes = self.open.iter().filter(|n| n.kind == Kind::Quote).count();
            // More `>` than the quotes around the list is a quote of its own, not a blank line.
            let between: Vec<_> = before[content.len()..].split('\n').collect();
            let lines = between.get(1..between.len() - 1).unwrap_or_default();
            if lines.iter().any(|line| line.matches('>').count() <= quotes) {
                self.loosen();
            }
        }
    }

    fn loosen(&mut self) {
        let mut kinds = self.open.iter_mut().rev().map(|node| &mut node.kind);
        if let Some(Kind::List { tight, .. }) = kinds.find(|k| matches!(k, Kind::List { .. })) {
            *tight = false;
        }
    }

    fn inline(&mut self, kind: Kind) {
        self.open_loose_text();
        self.attach(Node::new(kind));
    }

    /// The parser reports the text of a tight list item with no paragraph around it.
    fn open_loose_text(&mut self) {
        if matches!(self.top(), Some(Kind::Item(_) | Kind::Blocks | Kind::Quote)) {
            self.open.push(Node::new(Kind::Paragraph));
        }
    }

    fn end_loose_text(&mut self) {
        if let Some(text) = self.open.pop_if(|node| node.kind == Kind::Paragraph) {
            self.attach(text);
        }
    }
}

/// Moves footnotes to the end, numbered in the order the text refers to them.
fn number_notes(mut root: Node, mut notes: Vec<(String, Option<Node>)>) -> Node {
    fn refer(node: &mut Node, notes: &[(String, Option<Node>)], order: &mut Vec<usize>) {
        if let Kind::Reference(label) = &node.kind {
            let shown = match notes.iter().position(|(known, _)| known == label) {
                Some(note) => {
                    let place = order.iter().position(|n| *n == note).unwrap_or_else(|| {
                        order.push(note);
                        order.len() - 1
                    });
                    format!("[{}]", place + 1)
                }
                None => format!("[^{label}]"),
            };
            node.kind = Kind::Text(shown);
        }
        for child in &mut node.children {
            refer(child, notes, order);
        }
    }
    let mut order = Vec::new();
    refer(&mut root, &notes, &mut order);
    let mut list = Node::new(Kind::Footnotes);
    while let Some(&note) = order.get(list.children.len()) {
        let mut content = notes[note].1.take().unwrap_or(Node::new(Kind::Blocks));
        refer(&mut content, &notes, &mut order);
        list.children.push(content);
    }
    if !order.is_empty() {
        root.children.push(list);
    }
    root
}

/// `text` as shown, less the parts of its source that only mark a color.
fn without(text: &str, range: &Range<usize>, source: &str, markers: &[Range<usize>]) -> String {
    if source.get(range.clone()) != Some(text) {
        return text.into();
    }
    let shown = text.char_indices().filter(|(at, _)| {
        let at = range.start + at;
        let next = markers.partition_point(|marker| marker.end <= at);
        markers.get(next).is_none_or(|marker| at < marker.start)
    });
    shown.map(|(_, c)| c).collect()
}

/// Where `[words]{.blue}` marks a color: its bracket, and what closes it.
fn color_markers(text: &str, events: &[(Event<'_>, Range<usize>)]) -> Vec<Range<usize>> {
    let mut found: Vec<(usize, usize, usize)> = Vec::new();
    if !text.contains("]{") {
        return Vec::new();
    }
    let bytes = text.as_bytes();
    let mut limit = text.len();
    let mut code = false;
    let mut shown_text = Vec::new();
    for (event, range) in events {
        match event {
            Event::Start(Tag::CodeBlock(_)) => code = true,
            Event::End(TagEnd::CodeBlock) => code = false,
            Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::Item | Tag::TableCell) => {
                limit = range.end
            }
            Event::Text(shown) if !code && text.get(range.clone()) == Some(shown) => {
                shown_text.push(range);
                for at in range.clone().filter(|at| bytes[*at] == b'[') {
                    let image = at > 0 && bytes[at - 1] == b'!' && !escaped(bytes, at - 1);
                    let note = bytes.get(at + 1) == Some(&b'^');
                    if image || note || escaped(bytes, at) {
                        continue;
                    }
                    if let Some((close, end)) = color_span(&bytes[..limit], at) {
                        found.push((at, close, end));
                    }
                }
            }
            _ => {}
        }
    }
    // A bracket in a code span closes nothing.
    found.retain(|(_, close, _)| {
        let next = shown_text.partition_point(|range| range.end <= *close);
        shown_text
            .get(next)
            .is_some_and(|range| range.contains(close))
    });
    let pairs = found.into_iter();
    pairs
        .flat_map(|(at, close, end)| [at..at + 1, close..end])
        .collect()
}

/// Whether an odd number of backslashes stands before `at`.
fn escaped(text: &[u8], at: usize) -> bool {
    text[..at].iter().rev().take_while(|b| **b == b'\\').count() % 2 == 1
}

/// Where the words of the color span at `open` close, and where its attributes end.
fn color_span(text: &[u8], open: usize) -> Option<(usize, usize)> {
    let mut depth = 0_usize;
    let mut at = open + 1;
    let close = loop {
        match text.get(at).filter(|_| at < open + SPAN_WORDS)? {
            b'\\' => at += 1,
            b'[' => depth += 1,
            b']' if depth == 0 => break at,
            b']' => depth -= 1,
            _ => {}
        }
        at += 1;
    };
    let list = text.get(close + 1..)?.strip_prefix(b"{")?;
    let list = &list[..list.len().min(SPAN_LIST)];
    let end = list.iter().position(|b| *b == b'}')?;
    let list = std::str::from_utf8(&list[..end]).ok()?;
    is_color(list).then_some((close, close + 2 + end + 1))
}

/// Whether an attribute list names a color or a highlight and holds nothing but attributes.
fn is_color(list: &str) -> bool {
    let word = |name: &str| {
        name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let (mut colored, mut assigned) = (false, None);
    for part in list.split([' ', '\t']).filter(|part| !part.is_empty()) {
        if let Some((name, value)) = part.split_once('=') {
            let value = ['"', '\'']
                .iter()
                .find_map(|quote| value.strip_prefix(*quote)?.strip_suffix(*quote))
                .unwrap_or(value);
            if !word(name) || value.is_empty() || value.contains(['"', '\'', '{', '=']) {
                return false;
            }
            colored |= name.eq_ignore_ascii_case("mark");
            if name.eq_ignore_ascii_case("color") {
                assigned = Some(HUES.contains(&value));
            }
        } else {
            // Classes may run together, as in `.blue.mark`.
            for name in part
                .strip_prefix(['.', '#'])
                .unwrap_or(part)
                .split(['.', '#'])
            {
                if !word(name) {
                    return false;
                }
                colored |= name.eq_ignore_ascii_case("mark")
                    || HUES.iter().any(|hue| name.eq_ignore_ascii_case(hue));
            }
        }
    }
    assigned.unwrap_or(colored)
}

/// A formula or code in a line: breaks read as spaces, and one space of padding goes.
fn join_lines(text: &str) -> String {
    let lines: Vec<_> = text.split('\n').collect();
    let mut shown = lines[0].to_owned();
    for line in &lines[1..] {
        shown.push(' ');
        shown.push_str(line.trim_start_matches([' ', '\t']));
    }
    let inner = shown.strip_prefix(' ').and_then(|s| s.strip_suffix(' '));
    match inner.filter(|inner| !inner.trim().is_empty()) {
        Some(inner) => inner.to_owned(),
        None => shown,
    }
}

/// Rewrites a block fenced by `$$` lines as a `math` code block. The parser reads
/// `$$` inside paragraphs only, where a formula's `+` or `-` line would start a list.
fn fence_formulas(text: &str, options: Options) -> Option<String> {
    if !text.contains("$$") {
        return None;
    }
    let code: Vec<_> = events(text, options)
        .filter(|(event, _)| matches!(event, Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock)))
        .map(|(_, range)| range)
        .collect();
    let mut out = String::with_capacity(text.len());
    let mut open: Option<Formula> = None;
    let mut start = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_start_matches([' ', '\t', '>']);
        let body = after_marker(body).unwrap_or(body);
        let prefix = &line[..line.len() - body.len()];
        let quotes = prefix.matches('>').count();
        let info = body.trim_start_matches('$');
        let run = body.len() - info.len();
        let at = start + prefix.len();
        start += line.len();
        // Leaving the quote that holds a formula ends it.
        if let Some(left) = open.take_if(|formula| quotes < formula.quotes) {
            left.write(&mut out);
        }
        let closed = |formula: &mut Formula| run >= formula.run && info.trim().is_empty();
        if let Some(formula) = open.take_if(closed) {
            let fence = formula.write(&mut out);
            out.push_str(prefix);
            out.push_str(&fence);
            out.push_str(info);
        } else if let Some(formula) = &mut open {
            formula.lines.push_str(line);
        } else {
            out.push_str(prefix);
            if run >= 2 && !info.contains('$') && !code.iter().any(|c| c.contains(&at)) {
                let lines = format!("math {info}");
                open = Some(Formula { run, quotes, lines });
            } else {
                out.push_str(body);
            }
        }
    }
    if let Some(cut_off) = open {
        cut_off.write(&mut out);
    }
    Some(out)
}

/// A formula block being read: its fence's dollars, the quotes around it and its lines.
struct Formula {
    run: usize,
    quotes: usize,
    lines: String,
}

impl Formula {
    /// Writes the lines after a code fence that none of them can close, and returns the fence.
    fn write(self, out: &mut String) -> String {
        let runs = self.lines.split(|c| c != '~').map(str::len);
        let fence = "~".repeat(runs.max().unwrap_or(0).max(2) + 1);
        out.push_str(&fence);
        out.push_str(&self.lines);
        fence
    }
}

/// What follows a list item's marker, when `line` starts with one.
fn after_marker(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(['-', '*', '+']).or_else(|| {
        let digits = line.trim_start_matches(|c: char| c.is_ascii_digit());
        digits.strip_prefix(['.', ')']).filter(|_| digits != line)
    })?;
    let body = rest.trim_start_matches(' ');
    (body.len() < rest.len()).then_some(body)
}

/// Escapes marks that are text: emphasis inside a bare link, and the dollar sign of a
/// price or a shell variable. The parser would drop both from the answer. A footnote on
/// the line after a paragraph gets the blank line the parser needs, and a reference is
/// kept apart from a bracket after it. Bold and italic marks between punctuation and a
/// Korean, Chinese or Japanese character get the letter that lets the parser read them.
/// Also returns where the added characters are.
fn escape_literals(text: &str, options: Options) -> Option<(String, Vec<Range<usize>>)> {
    let math = options.contains(Options::ENABLE_MATH) && text.contains('$');
    if !math && !text.contains(['*', '_', '~', '^']) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut escapes = Vec::new();
    let mut notes = Vec::new();
    let mut labels = Vec::new();
    let mut references = Vec::new();
    let mut stars = Vec::new();
    let mut letters = Vec::new();
    let (mut inert, mut linked) = (0_usize, 0);
    for (event, range) in events(text, options) {
        match &event {
            Event::Start(Tag::Emphasis | Tag::Strong) if inert == 0 => {
                let len = if matches!(event, Event::Start(Tag::Strong)) {
                    2
                } else {
                    1
                };
                let marks = (range.start..range.start + len).chain(range.end - len..range.end);
                stars.extend(marks.filter(|at| bytes[*at] == b'*'));
            }
            Event::Text(_) if inert == 0 => {
                let marks = range.clone().filter(|at| bytes[*at] == b'*');
                stars.extend(marks.filter(|at| !escaped(bytes, *at)));
            }
            // Marks pair up within one block only.
            Event::Start(tag) if !within_line(&tag.to_end()) => {
                letters.append(&mut joined_emphasis(text, &mut stars));
            }
            Event::End(tag) if !within_line(tag) => {
                letters.append(&mut joined_emphasis(text, &mut stars));
            }
            _ => {}
        }
        match event {
            Event::Start(Tag::CodeBlock(_)) => inert += 1,
            Event::End(TagEnd::CodeBlock) => inert -= 1,
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) => {
                inert += 1;
                references.extend(joined_reference(text, range.start));
            }
            Event::End(TagEnd::Link | TagEnd::Image) => inert -= 1,
            Event::Start(Tag::FootnoteDefinition(label)) => labels.push(label.to_lowercase()),
            Event::Text(_) | Event::InlineMath(_) if inert == 0 => {
                for at in range.clone() {
                    if at >= linked
                        && let Some(end) = bare_link(text, at)
                    {
                        let marks = (at..end).filter(|i| matches!(bytes[*i], b'*' | b'_' | b'~'));
                        escapes.extend(marks.filter(|i| !escaped(bytes, *i)));
                        linked = end;
                    }
                }
                if matches!(event, Event::InlineMath(_)) {
                    if !opens_formula(text, &range) {
                        escapes.push(range.start);
                    }
                    if !closes_formula(bytes, &range) {
                        escapes.push(range.end - 1);
                    }
                    continue;
                }
                if footnote_line(text, range.start) {
                    notes.push(range.start);
                    labels.extend(note_label(text, range.start).map(|(label, _)| label));
                }
                references.extend(range.clone().filter_map(|at| joined_reference(text, at)));
                if math {
                    escapes.extend(range.filter(|at| literal_dollar(bytes, *at)));
                }
            }
            _ => {}
        }
    }
    let joined = references
        .into_iter()
        .filter(|(label, _)| labels.contains(label));
    // Any text between the two will do: it is left out of the answer again.
    let joined = joined.map(|(_, after)| (after, ".".to_owned()));
    let notes = notes.into_iter().map(|at| {
        // The new line stays in the quote or the list item it splits.
        let before = &text[..at];
        let line = before.rfind('\n').map_or(0, |end| end + 1);
        (at, format!("\n{}", &before[line..]))
    });
    // An escaped mark is text, and a letter before its backslash would undo the escape.
    letters.retain(|(at, _)| !escapes.contains(at));
    let letters = letters
        .into_iter()
        .map(|(at, added)| (at, added.to_owned()));
    let escapes = escapes.into_iter().map(|at| (at, "\\".to_owned()));
    let mut edits: Vec<_> = notes.chain(escapes).chain(joined).chain(letters).collect();
    if edits.is_empty() {
        return None;
    }
    edits.sort_unstable();
    edits.dedup();
    let mut out = String::with_capacity(text.len() + edits.len());
    let mut added = Vec::with_capacity(edits.len());
    let mut from = 0;
    for (at, mark) in edits {
        out.push_str(&text[from..at]);
        added.push(out.len()..out.len() + mark.len());
        out.push_str(&mark);
        from = at;
    }
    out.push_str(&text[from..]);
    Some((out, added))
}

fn within_line(tag: &TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Emphasis
            | TagEnd::Strong
            | TagEnd::Strikethrough
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::Link
            | TagEnd::Image
    )
}

/// Takes the places of one block's `*` and returns where a letter makes a pair readable.
///
/// CommonMark lets `**` close after punctuation only when a space or more punctuation
/// follows. Korean puts a particle there, as in `**\u{201c}word\u{201d}**\u{c740}`, and may
/// open bold right after a word. A letter between the punctuation and the mark allows both.
/// The dot beside it lets a `_` there still open or close its own emphasis.
fn joined_emphasis(text: &str, stars: &mut Vec<usize>) -> Vec<(usize, &'static str)> {
    stars.sort_unstable();
    stars.dedup();
    let runs: Vec<Range<usize>> = stars
        .chunk_by(|a, b| a + 1 == *b)
        .map(|run| run[0]..run[0] + run.len())
        .collect();
    stars.clear();
    let mut letters = Vec::new();
    // Marks still open, by length: where each starts, the letter it needs and
    // whether it reads as the start of emphasis rather than the end of a glob.
    let mut open: [Vec<(usize, Option<usize>, bool)>; 3] = Default::default();
    for run in runs.iter().filter(|run| run.len() <= 3) {
        let before = text[..run.start].chars().next_back().unwrap_or(' ');
        let after = text[run.end..].chars().next().unwrap_or(' ');
        let mark = |c: char| !c.is_alphanumeric() && !c.is_whitespace();
        let bold = run.len() > 1;
        // A lone `*` is often a glob or a product, so only quotes and brackets count there.
        let ends = mark(before) && !"/\\*|".contains(before) && (bold || closes_quote(before));
        let starts = mark(after) && !"/\\*|".contains(after) && bold;
        let closes = !before.is_whitespace() && (!mark(before) || !after.is_alphanumeric());
        let opens = !after.is_whitespace() && (!mark(after) || !before.is_alphanumeric());
        let late_close = !closes && ends && is_cjk(after);
        let late_open = !opens && starts && is_cjk(before);
        let level = run.len() - 1;
        if (closes || late_close)
            && let Some((start, letter, sound)) = open[level].pop()
        {
            for marks in &mut open {
                marks.retain(|(at, ..)| *at < start);
            }
            if sound {
                letters.extend(letter.map(|at| (at, "x.")));
                letters.extend(late_close.then_some((run.start, ".x")));
            }
        } else if opens || late_open {
            let sound = before != '/' && (bold || !closes_quote(before));
            open[level].push((run.start, late_open.then_some(run.end), sound));
        }
    }
    letters
}

fn closes_quote(c: char) -> bool {
    let quotes = "\"'`)]}>\u{2019}\u{201d}\u{203a}\u{bb}";
    let wide = "\u{3009}\u{300b}\u{300d}\u{300f}\u{3011}\u{3015}\u{ff09}\u{ff3d}\u{ff63}";
    quotes.contains(c) || wide.contains(c)
}

/// A Korean, Chinese or Japanese letter, which may follow a word without a space.
fn is_cjk(c: char) -> bool {
    let block = matches!(c,
        '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{9fff}' | '\u{a960}'..='\u{a97f}'
        | '\u{ac00}'..='\u{d7ff}' | '\u{f900}'..='\u{faff}' | '\u{ff66}'..='\u{ffdc}'
        | '\u{20000}'..='\u{3ffff}');
    block && c.is_alphanumeric()
}

/// The label of the `[^label]` at `at`, in lower case, and where its bracket ends.
fn note_label(text: &str, at: usize) -> Option<(String, usize)> {
    let rest = text.get(at..)?.strip_prefix("[^")?;
    let end = |b: u8| b == b']' || b.is_ascii_whitespace();
    let len = rest.bytes().take(NOTE_LABEL).position(end)?;
    (len > 0 && rest[len..].starts_with(']')).then(|| (rest[..len].to_lowercase(), at + len + 3))
}

/// Whether a line inside a paragraph starts a footnote, `[^label]: text`, at `at`.
fn footnote_line(text: &str, at: usize) -> bool {
    note_label(text, at).is_some_and(|(_, end)| text[end..].starts_with(':'))
        && text[..at].trim_end_matches([' ', '>']).ends_with('\n')
}

/// A footnote reference with `[` or `(` right after it, which the parser reads as a link.
/// Returns its label and where that bracket is.
fn joined_reference(text: &str, at: usize) -> Option<(String, usize)> {
    let (label, end) = note_label(text, at).filter(|_| !escaped(text.as_bytes(), at))?;
    let after = &text[end..];
    let joined = after.starts_with('(') || after.starts_with('[') && !after.starts_with("[^");
    joined.then_some((label, end))
}

/// Where the bare link that starts at `at` ends, its trailing punctuation left out.
fn bare_link(text: &str, at: usize) -> Option<usize> {
    let rest = text.get(at..)?;
    let schemes = ["https://", "http://", "ftp://", "www."];
    let scheme = schemes.iter().find(|scheme| {
        let start = rest.get(..scheme.len());
        start.is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })?;
    let before = text[..at].bytes().next_back();
    if before.is_some_and(|b| !b.is_ascii_whitespace() && !b"*_~(|".contains(&b)) {
        return None;
    }
    let len = rest
        .find(|c: char| c.is_ascii_whitespace() || matches!(c, '<' | '`' | '|'))
        .unwrap_or(rest.len());
    let link =
        rest[..len].trim_end_matches(['?', '!', '.', ',', ':', '*', '_', '~', '\'', '"', ';', ')']);
    (link.len() > scheme.len()).then_some(at + link.len())
}

/// Whether a lone `$` is a price (`$5`) or a variable (`$HOME/bin`) by what follows it.
fn literal_dollar(text: &[u8], at: usize) -> bool {
    let lone = text[at] == b'$'
        && text.get(at + 1) != Some(&b'$')
        && (at == 0 || text[at - 1] != b'$' || escaped(text, at - 1));
    lone && !escaped(text, at) && (amount(&text[at + 1..]) || variable(&text[at + 1..]))
}

/// Whether the `$` that starts `formula` opens one. A price does when a sign follows that
/// only math writes, as in `$2 + 2 = 4$`.
fn opens_formula(text: &str, formula: &Range<usize>) -> bool {
    let bytes = text.as_bytes();
    let inner = &bytes[formula.start + 1..formula.end - 1];
    let signs = b"=^_\\{}<>";
    !literal_dollar(bytes, formula.start)
        || amount(&bytes[formula.start + 1..])
            && !inner.contains(&b'$')
            && inner.iter().any(|b| signs.contains(b))
}

fn closes_formula(text: &[u8], formula: &Range<usize>) -> bool {
    let digit = text.get(formula.end).is_some_and(u8::is_ascii_digit);
    !digit && !literal_dollar(text, formula.end - 1)
}

fn amount(after: &[u8]) -> bool {
    let ends = |rest: &[u8]| match rest {
        [] | [0xe2, 0x80, 0x93 | 0x94, ..] => true,
        [byte, ..] => byte.is_ascii_whitespace() || b".,;:!?)]'\"`/-".contains(byte),
    };
    let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
    let rest = &after[digits..];
    let magnitude = rest.first().is_some_and(|b| b"kKmMbB".contains(b));
    digits > 0 && (ends(rest) || magnitude && ends(&rest[1..]))
}

fn variable(after: &[u8]) -> bool {
    let named = |b: &&u8| b.is_ascii_uppercase() || b.is_ascii_digit() || **b == b'_';
    let name = after.iter().take_while(named).count();
    if after.first().is_none_or(u8::is_ascii_digit) {
        return false;
    }
    match after.get(name) {
        Some(byte) if byte.is_ascii_whitespace() => name >= 3,
        Some(byte) => name >= 2 && b"/:.,;)]'\"`".contains(byte),
        None => name >= 2,
    }
}
