// SPDX-License-Identifier: AGPL-3.0-only
//! The sheet above the composer where a person chooses a model, an effort, a
//! conversation or a skill. It only keeps what the person did. Everything it
//! shows is read again for each frame, so a list that arrives late or changes
//! never moves the selection to something else.
use crate::{
    editor::{printable, width},
    panel::{ends, tokens},
    sessions::Recent,
    style::{Ink, Line, keys},
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use psys::protocol::{ModelRoute, ModelSource, RouteState, SkillView};
use psys_types::At;
use std::ops::Range;

/// Choices shown at once in a tall window.
const SHOWN: usize = 14;
/// Models come in one group for each provider, so more of them have to fit.
const SHOWN_MODELS: usize = 24;
/// The widest gauge. A longer one is harder to read, not finer.
const GAUGE: usize = 76;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Model,
    Effort,
    Session,
    Skill,
}

/// What the sheet reads.
pub struct Source<'a> {
    pub model: Option<&'a str>,
    /// `None` leaves the choice to the model.
    pub effort: Option<&'a str>,
    /// The one that waits for the end of the work.
    pub next_effort: Option<&'a str>,
    /// `None` until the core has answered.
    pub routes: Option<&'a [ModelRoute]>,
    pub sessions: &'a [Recent],
    /// The open conversation.
    pub session: &'a str,
    pub skills: &'a [SkillView],
    /// The names of the skills are on their way.
    pub learning: bool,
}

/// What the person decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Act {
    Stay,
    Close,
    /// Only what differs from the settings in use.
    Change {
        model: Option<String>,
        effort: Option<String>,
        /// Set for a model on another connection.
        provider: Option<String>,
    },
    Open(String),
    Skill(String),
}

struct Level {
    name: &'static str,
    /// The aperture opens as the model thinks longer.
    mark: &'static str,
    about: &'static str,
    /// Quarters of speed and of depth. `None` if only the model knows.
    trade: Option<(usize, usize)>,
    /// Offered without being the setting in use.
    usual: bool,
}

const fn level(
    name: &'static str,
    mark: &'static str,
    about: &'static str,
    trade: Option<(usize, usize)>,
    usual: bool,
) -> Level {
    Level {
        name,
        mark,
        about,
        trade,
        usual,
    }
}

const LEVELS: [Level; 8] = [
    level(
        "default",
        "\u{25cc}",
        "The model decides how long",
        None,
        true,
    ),
    level(
        "none",
        "\u{25cb}",
        "Answers without thinking",
        Some((4, 0)),
        false,
    ),
    level(
        "minimal",
        "\u{25cb}",
        "Hardly any thinking",
        Some((4, 1)),
        false,
    ),
    level(
        "low",
        "\u{25d4}",
        "Quick answers to simple tasks",
        Some((4, 1)),
        true,
    ),
    level(
        "medium",
        "\u{25d1}",
        "Balances speed and depth",
        Some((3, 2)),
        true,
    ),
    level(
        "high",
        "\u{25d5}",
        "Thinks longer about hard problems",
        Some((2, 3)),
        true,
    ),
    level(
        "xhigh",
        "\u{25cf}",
        "Thinks longest, at the slowest pace",
        Some((1, 4)),
        true,
    ),
    level(
        "max",
        "\u{25cf}",
        "The model's own limit",
        Some((1, 4)),
        false,
    ),
];

const DEFAULT: &str = "default";

/// What tells one row from every other: the connection of a model, if it is not
/// the one in use, and the value. Two connections can offer the same name.
type Key = (Option<String>, String);

/// One row that can be chosen.
struct Item {
    route: Option<String>,
    value: String,
    label: String,
    detail: String,
    meta: String,
    current: bool,
}

impl Item {
    fn key(&self) -> Key {
        (self.route.clone(), self.value.clone())
    }

    fn is(&self, key: Option<&Key>) -> bool {
        key.is_some_and(|(route, value)| *route == self.route && *value == self.value)
    }
}

/// One row of the list.
enum Entry {
    Gap,
    Head(Line, Line),
    Item(Item),
}

#[derive(Clone)]
enum Hit {
    Item(Key),
    /// The cells of each stop of the gauge.
    Dial(Vec<(Range<usize>, &'static str)>),
}

pub struct Sheet {
    pub rows: Vec<Line>,
    /// Where the filter goes on, if it takes text.
    pub cursor: Option<(usize, usize)>,
}

pub struct Picker {
    pub kind: Kind,
    filter: String,
    /// The value of the selected row. `None` until a key or the list sets it.
    chosen: Option<Key>,
    /// The level the person set. `None` keeps the one in use.
    effort: Option<&'static str>,
    /// The dial of the model sheet takes the keys.
    dial: bool,
    first: usize,
    /// The choices of the last frame, for a page.
    page: usize,
    /// Why nothing was applied.
    pub note: Option<&'static str>,
    hits: Vec<(usize, Hit)>,
    /// How many rows the sheet covers.
    height: usize,
    origin: (usize, usize),
}

fn spaced(text: &str) -> String {
    let letters: Vec<_> = text.chars().map(String::from).collect();
    letters.join(" ")
}

/// As much of a line of `mark` as fits, also where the terminal draws it wide.
fn rule(mark: &str, cols: usize) -> String {
    mark.repeat(cols / width(mark).max(1))
}

fn head(title: &str, now: &str, cols: usize) -> Line {
    let mut line = Line::new(Ink::Muted, "\u{2500}")
        .with(Ink::Accent, "\u{25dc} ")
        .with(Ink::Mark, spaced(title))
        .with(Ink::Accent, " \u{25dd}");
    let tail = Line::new(Ink::Text, format!(" {now} ")).with(Ink::Muted, "\u{2500}\u{2500}");
    let room = cols.saturating_sub(line.width() + 4);
    let tail = if now.is_empty() || room < 12 {
        Line::default()
    } else if tail.width() <= room {
        tail
    } else {
        let now = Line::new(Ink::Text, now).shorten(room - 4);
        Line::new(Ink::Text, " ")
            .with(Ink::Text, now.text())
            .with(Ink::Text, " ")
            .with(Ink::Muted, "\u{2500}\u{2500}")
    };
    let free = cols.saturating_sub(line.width() + tail.width());
    line.push(Ink::Muted, &rule("\u{2500}", free));
    line.append(&tail);
    line.clip(cols)
}

/// Whether a connection can answer, and when it can again.
fn badge(route: &ModelRoute) -> Line {
    match route.state {
        RouteState::Ready => Line::new(Ink::Added, "ready"),
        RouteState::SignInNeeded => Line::new(Ink::Waiting, "sign in again"),
        RouteState::NoClient => Line::new(Ink::Failed, "client not installed"),
        RouteState::LimitReached => {
            let resets = route
                .resets_ms
                .and_then(|at| psys_session_journal::local_time(At(at)));
            // The offset says nothing to a person at this computer.
            let resets = resets.as_deref().and_then(|time| time.rsplit_once(' '));
            let resets = resets.map_or_else(String::new, |(time, _)| format!(", resets {time}"));
            Line::new(Ink::Waiting, format!("limit reached{resets}"))
        }
    }
}

fn hairline(cols: usize) -> Line {
    Line::new(Ink::Muted, rule("\u{2500}", cols))
}

/// The rail and the band that mark the row the keys act on.
fn focus(line: &Line, on: bool, cols: usize) -> Line {
    let mut row = Line::new(Ink::Accent, if on { "\u{258e} " } else { "  " });
    // A terminal can draw the rail two cells wide.
    if width("\u{258e}") > 1 && on {
        row = Line::new(Ink::Accent, "\u{258e}");
    }
    row.append(line);
    if on { row.band(cols) } else { row.clip(cols) }
}

impl Picker {
    pub fn new(kind: Kind) -> Self {
        Self {
            kind,
            filter: String::new(),
            chosen: None,
            effort: None,
            dial: false,
            first: 0,
            page: 1,
            note: None,
            hits: Vec::new(),
            height: 0,
            origin: (0, 0),
        }
    }

    pub fn place(&mut self, x: usize, y: usize, height: usize) {
        self.height = height;
        self.origin = (x, y);
    }

    fn matches(&self, texts: &[&str]) -> bool {
        let text = texts.join(" ").to_lowercase();
        let filter = self.filter.to_lowercase();
        filter.split_whitespace().all(|word| text.contains(word))
    }

    fn entries(&self, source: &Source) -> Vec<Entry> {
        let mut entries = match self.kind {
            Kind::Model => self.models(source),
            Kind::Session => self.sessions(source),
            Kind::Skill => self.skills(source),
            Kind::Effort => vec![],
        };
        if matches!(entries.last(), Some(Entry::Gap)) {
            entries.pop();
        }
        entries
    }

    fn models(&self, source: &Source) -> Vec<Entry> {
        let mut entries = Vec::new();
        let muted = |text: &str| Line::new(Ink::Muted, text);
        let item = |id: &str, window: Option<u64>, route: Option<&str>| Item {
            route: route.map(Into::into),
            value: id.into(),
            label: id.into(),
            detail: String::new(),
            meta: window.map_or_else(String::new, |n| format!("{} context", tokens(n))),
            current: route.is_none() && source.model == Some(id),
        };
        let Some(routes) = source.routes else {
            // The setting in use is known before any list.
            let current = source.model.filter(|id| self.matches(&[id]));
            entries.extend(current.map(|id| Entry::Item(item(id, None, None))));
            entries.push(Entry::Gap);
            entries.push(Entry::Head(
                muted("Asking for the other models\u{2026}"),
                Line::default(),
            ));
            return self.with_typed(entries);
        };
        // A list from before the last change may lack the model in use. Without
        // it, a new effort would also move to the first model of the list.
        let listed = |id: &str| {
            let active = routes.iter().filter(|route| route.active);
            active.flat_map(|route| &route.models).any(|m| m.id == id)
        };
        let current = source.model.filter(|id| !listed(id) && self.matches(&[id]));
        if let Some(id) = current {
            entries.push(Entry::Item(item(id, None, None)));
            entries.push(Entry::Gap);
        }
        let mut elsewhere = Vec::new();
        for route in routes {
            let mut name = Line::new(Ink::Text, &route.name);
            for account in &route.accounts {
                name.push(Ink::Muted, &format!(" \u{b7} {account}"));
            }
            // Nothing here can be chosen, so only say why.
            let how = match (&route.setting, route.state) {
                _ if route.active => None,
                (Some(setting), _) => Some(format!("signed in \u{b7} needs {setting}")),
                (None, RouteState::NoClient) => {
                    Some("signed in \u{b7} its official client is not installed".into())
                }
                _ => None,
            };
            if let Some(how) = how {
                if self.matches(&[&route.name]) {
                    elsewhere.push(Entry::Head(muted(&route.name), muted(&how)));
                }
                continue;
            }
            let elsewhere = route.provider.as_deref().filter(|_| !route.active);
            let accounts = route.accounts.join(" ");
            let models = route.models.iter();
            let items: Vec<_> = models
                .filter(|model| self.matches(&[&model.id, &route.name, &accounts]))
                .map(|model| Entry::Item(item(&model.id, model.window, elsewhere)))
                .collect();
            if !items.is_empty() {
                let known = match route.source {
                    ModelSource::Listed => "listed by this connection",
                    ModelSource::Known => "published names, a plan may lack some",
                    ModelSource::Unlisted => "this connection has no list",
                };
                let mut about = badge(route);
                // What stands in the way matters more than where the names are from.
                if route.state == RouteState::Ready {
                    about.push(Ink::Muted, &format!(" \u{b7} {known}"));
                }
                entries.push(Entry::Head(name, about));
                entries.extend(items);
                entries.push(Entry::Gap);
            }
        }
        let mut entries = self.with_typed(entries);
        if !elsewhere.is_empty() {
            if !matches!(entries.last(), None | Some(Entry::Gap)) {
                entries.push(Entry::Gap);
            }
            entries.extend(elsewhere);
        }
        entries
    }

    /// Any name can be typed, since no list has to be complete.
    fn with_typed(&self, mut entries: Vec<Entry>) -> Vec<Entry> {
        let typed = self.filter.trim();
        let listed = |entry: &Entry| matches!(entry, Entry::Item(item) if item.value == typed);
        if !typed.is_empty() && !typed.contains(char::is_whitespace) && !entries.iter().any(listed)
        {
            entries.push(Entry::Item(Item {
                route: None,
                value: typed.into(),
                label: typed.into(),
                detail: String::new(),
                meta: "use this ID as typed".into(),
                current: false,
            }));
        }
        entries
    }

    fn sessions(&self, source: &Source) -> Vec<Entry> {
        let mut entries = Vec::new();
        for (here, title) in [(true, "This folder"), (false, "Other folders")] {
            let sessions = source.sessions.iter().filter(|s| s.here == here);
            let items: Vec<_> = sessions
                .filter(|s| {
                    let folder = s.folder.as_deref().unwrap_or_default();
                    self.matches(&[s.title(), &s.id, folder])
                })
                .map(|s| {
                    let id = if s.title() == s.id { "" } else { &s.id };
                    Entry::Item(Item {
                        route: None,
                        value: s.id.clone(),
                        label: s.title().into(),
                        detail: id.into(),
                        meta: s.when_and_where(),
                        current: s.id == source.session,
                    })
                })
                .collect();
            if !items.is_empty() {
                let count = Line::new(Ink::Muted, items.len().to_string());
                entries.push(Entry::Head(Line::new(Ink::Text, title), count));
                entries.extend(items);
                entries.push(Entry::Gap);
            }
        }
        entries
    }

    fn skills(&self, source: &Source) -> Vec<Entry> {
        let mut entries = Vec::new();
        for (project, title) in [(true, "This project"), (false, "Included with Psyche")] {
            let skills = source.skills.iter().filter(|s| s.project == project);
            let items: Vec<_> = skills
                .filter(|s| self.matches(&[&s.name, &s.about]))
                .map(|s| {
                    Entry::Item(Item {
                        route: None,
                        value: s.name.clone(),
                        label: s.name.clone(),
                        detail: s.about.clone(),
                        meta: String::new(),
                        current: false,
                    })
                })
                .collect();
            if !items.is_empty() {
                let count = Line::new(Ink::Muted, items.len().to_string());
                entries.push(Entry::Head(Line::new(Ink::Text, title), count));
                entries.extend(items);
                entries.push(Entry::Gap);
            }
        }
        entries
    }

    /// The row Enter takes: the person's, then the one in use, then the first.
    fn selected<'a>(&self, entries: &'a [Entry]) -> Option<&'a Item> {
        let mut items = entries.iter().filter_map(|entry| match entry {
            Entry::Item(item) => Some(item),
            _ => None,
        });
        let chosen = self.chosen.as_ref();
        let mine = items.clone().find(|item| item.is(chosen));
        // After typing, the best match is what the person looks for.
        let current = items.clone().find(|i| i.current && self.filter.is_empty());
        mine.or(current).or_else(|| items.next())
    }

    /// The levels of the dial for one model, with the one in use.
    fn levels(
        &self,
        source: &Source,
        model: Option<&str>,
        route: Option<&str>,
    ) -> Vec<&'static Level> {
        let routes = source.routes.into_iter().flatten();
        let mut models = routes
            .filter(|one| match route {
                Some(route) => one.provider.as_deref() == Some(route),
                None => one.active,
            })
            .flat_map(|route| &route.models);
        let known = models.find(|view| Some(&*view.id) == model);
        let now = source.effort.unwrap_or(DEFAULT);
        LEVELS
            .iter()
            .filter(|level| {
                let accepted = known.is_none_or(|v| v.efforts.iter().any(|e| e == level.name));
                level.name == DEFAULT
                    || (level.usual && accepted)
                    // The model in use has already taken its own setting.
                    || (level.name == now && ((source.model == model && route.is_none()) || accepted))
            })
            .collect()
    }

    /// Where the dial stands: the wanted level, or the deepest one below it
    /// that this model takes.
    fn stop(&self, levels: &[&'static Level], source: &Source) -> usize {
        let wanted = self.effort.or(source.next_effort).or(source.effort);
        let wanted = wanted.unwrap_or(DEFAULT);
        let rank = |name: &str| LEVELS.iter().position(|level| level.name == name);
        let wanted = rank(wanted);
        let below = |level: &&Level| rank(level.name) <= wanted;
        levels.iter().rposition(below).unwrap_or(0)
    }

    fn turn(&mut self, source: &Source, to: impl FnOnce(usize, usize) -> usize) {
        let entries = self.entries(source);
        let (model, route) = match (self.kind, self.selected(&entries)) {
            (Kind::Model, Some(item)) => (Some(&*item.value), item.route.as_deref()),
            (Kind::Model, None) => (None, None),
            _ => (source.model, None),
        };
        let levels = self.levels(source, model, route);
        let at = to(self.stop(&levels, source), levels.len() - 1);
        self.effort = levels.get(at).map(|level| level.name).or(self.effort);
    }

    /// The level beside the one that is chosen now, without any sheet.
    pub fn beside(source: &Source, more: bool) -> Option<&'static str> {
        let mut picker = Self::new(Kind::Effort);
        picker.turn_by(source, more);
        picker.effort
    }

    fn turn_by(&mut self, source: &Source, more: bool) {
        self.turn(source, |at, last| {
            if more {
                (at + 1).min(last)
            } else {
                at.saturating_sub(1)
            }
        });
    }

    /// Move the selection. Only single steps go around the ends.
    fn step(&mut self, source: &Source, by: isize) {
        let entries = self.entries(source);
        let chosen = self.selected(&entries).map(Item::key);
        let values: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Item(item) => Some(item),
                _ => None,
            })
            .collect();
        let Some(at) = values.iter().position(|item| item.is(chosen.as_ref())) else {
            return;
        };
        let last = values.len() as isize - 1;
        let to = match at as isize + by {
            -1 if by == -1 => last,
            to if to > last && by == 1 => 0,
            to => to.clamp(0, last),
        };
        self.chosen = Some(values[to as usize].key());
    }

    fn type_text(&mut self, text: &str) {
        self.filter.push_str(text);
        self.retyped();
    }

    fn retyped(&mut self) {
        self.chosen = None;
        self.first = 0;
        self.dial = false;
    }

    pub fn paste(&mut self, text: &str) {
        if self.kind != Kind::Effort {
            let line = text.trim().lines().next().unwrap_or_default();
            let line: String = line.chars().filter(|c| !c.is_control()).collect();
            self.type_text(&line);
        }
    }

    fn apply(&self, source: &Source) -> Act {
        let entries = self.entries(source);
        let item = self.selected(&entries);
        match self.kind {
            Kind::Session => item.map_or(Act::Stay, |item| match item.current {
                true => Act::Close,
                false => Act::Open(item.value.clone()),
            }),
            Kind::Skill => item.map_or(Act::Stay, |item| Act::Skill(item.value.clone())),
            Kind::Model | Kind::Effort => {
                let (model, route) = match (self.kind, item) {
                    (Kind::Model, Some(item)) => (Some(&*item.value), item.route.as_deref()),
                    (Kind::Model, None) => return Act::Stay,
                    _ => (source.model, None),
                };
                let levels = self.levels(source, model, route);
                let effort = levels[self.stop(&levels, source)].name;
                let changed = model.filter(|_| model != source.model || route.is_some());
                let now = source.next_effort.or(source.effort);
                let same = effort == now.unwrap_or(DEFAULT);
                if changed.is_none() && same {
                    return Act::Close;
                }
                Act::Change {
                    model: changed.map(str::to_owned),
                    // A new model would otherwise start with its own default.
                    effort: Some(effort.to_owned()),
                    provider: route.map(str::to_owned),
                }
            }
        }
    }

    pub fn key(&mut self, key: KeyEvent, source: &Source) -> Act {
        use KeyCode::*;
        self.note = None;
        if key
            .modifiers
            .intersects(KeyModifiers::SUPER | KeyModifiers::HYPER | KeyModifiers::META)
        {
            return Act::Stay;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            match key.code {
                Char('p') if self.kind != Kind::Effort => self.step(source, -1),
                Char('n') if self.kind != Kind::Effort => self.step(source, 1),
                Char('u') => {
                    self.filter.clear();
                    self.retyped();
                }
                _ => (),
            }
            return Act::Stay;
        }
        let dials = matches!(self.kind, Kind::Model | Kind::Effort);
        let dialing = self.kind == Kind::Effort || self.dial;
        match key.code {
            Esc => return Act::Close,
            Enter => return self.apply(source),
            Tab | BackTab if self.kind == Kind::Model => self.dial = !self.dial,
            Left | Right if dials => self.turn_by(source, key.code == Right),
            Up | Down if dialing => self.turn_by(source, key.code == Up),
            Home if dialing => self.turn(source, |_, _| 0),
            End if dialing => self.turn(source, |_, last| last),
            Char(c @ '1'..='9') if dialing => {
                let to = c as usize - '1' as usize;
                self.turn(source, |at, last| if to <= last { to } else { at });
            }
            Up => self.step(source, -1),
            Down => self.step(source, 1),
            PageUp if !dialing => self.step(source, -(self.page.max(2) as isize)),
            PageDown if !dialing => self.step(source, self.page.max(2) as isize),
            Home => self.step(source, isize::MIN / 2),
            End => self.step(source, isize::MAX / 2),
            Backspace if self.kind != Kind::Effort => {
                self.filter.pop();
                self.retyped();
            }
            Char(c) if self.kind != Kind::Effort && !key.modifiers.contains(KeyModifiers::ALT) => {
                self.type_text(&c.to_string());
            }
            _ => (),
        }
        Act::Stay
    }

    fn hit(&self, column: usize, row: usize) -> Option<(usize, &Hit)> {
        let y = row.checked_sub(self.origin.1)?;
        let x = column.checked_sub(self.origin.0)?;
        let (_, hit) = self.hits.iter().find(|(at, _)| *at == y)?;
        Some((x, hit))
    }

    pub fn covers(&self, row: usize) -> bool {
        (self.origin.1..self.origin.1 + self.height).contains(&row)
    }

    /// The wheel turns the dial under the pointer, and moves the list elsewhere.
    pub fn wheel(&mut self, column: usize, row: usize, up: bool, source: &Source) {
        let dial = matches!(self.hit(column, row), Some((_, Hit::Dial(_))));
        if dial || self.kind == Kind::Effort {
            self.turn_by(source, up);
        } else {
            // The end of the list is the end of the wheel's way.
            let entries = self.entries(source);
            let before = self.selected(&entries).map(Item::key);
            let items = entries.iter().filter_map(|entry| match entry {
                Entry::Item(item) => Some(item.key()),
                _ => None,
            });
            let end = if up {
                items.clone().next()
            } else {
                items.clone().next_back()
            };
            if before != end {
                self.step(source, if up { -1 } else { 1 });
            }
        }
    }

    /// A click only selects. Enter applies.
    pub fn click(&mut self, column: usize, row: usize) {
        match self.hit(column, row).map(|(x, hit)| (x, hit.clone())) {
            Some((_, Hit::Item(key))) => {
                self.chosen = Some(key);
                self.dial = false;
            }
            Some((x, Hit::Dial(stops))) => {
                let stop = stops.into_iter().find(|(cells, _)| cells.contains(&x));
                self.effort = stop.map(|(_, name)| name).or(self.effort);
            }
            None => (),
        }
    }

    /// The gauge with `gap` cells between two stops, and the cells of each stop.
    fn gauge(levels: &[&'static Level], at: usize, gap: usize) -> (Line, Vec<Range<usize>>) {
        let mut line = Line::default();
        let mut cells = Vec::new();
        for (n, level) in levels.iter().enumerate() {
            if n > 0 {
                let (ink, mark) = if n <= at {
                    (Ink::Accent, "\u{2501}")
                } else {
                    (Ink::Muted, "\u{2500}")
                };
                let bar = rule(mark, gap);
                line.push(ink, &bar);
                line.push(ink, &" ".repeat(gap - width(&bar)));
            }
            let from = line.width();
            let ink = match n.cmp(&at) {
                std::cmp::Ordering::Less => Ink::Accent,
                std::cmp::Ordering::Equal => Ink::Mark,
                std::cmp::Ordering::Greater => Ink::Muted,
            };
            line.push(ink, level.mark);
            cells.push(from..line.width());
        }
        (line, cells)
    }

    /// Clicks go to the nearest stop.
    fn reach(
        levels: &[&'static Level],
        cells: &[Range<usize>],
        x: usize,
    ) -> Vec<(Range<usize>, &'static str)> {
        let mut from = 0;
        let mut stops = Vec::new();
        for (n, level) in levels.iter().enumerate() {
            let to = cells.get(n + 1).map_or(usize::MAX, |next| {
                x + (cells[n].end + next.start).div_ceil(2)
            });
            stops.push((from..to, level.name));
            from = to;
        }
        stops
    }

    /// The dial of the model sheet, in one row.
    fn dial_row(&self, levels: &[&'static Level], at: usize, cols: usize) -> (Line, Hit) {
        let mut line = Line::new(Ink::Mark, spaced("EFFORT")).with(Ink::Text, "   ");
        if cols < 50 {
            line = Line::default();
        }
        let x = 2 + line.width();
        let (gauge, cells) = Self::gauge(levels, at, if cols < 100 { 3 } else { 5 });
        line.append(&gauge);
        line.push(Ink::Mark, &format!("   {}", levels[at].name));
        let about = format!("  {}", levels[at].about);
        if line.width() + width(&about) + 3 <= cols {
            line.push(Ink::Muted, &about);
        }
        let hit = Hit::Dial(Self::reach(levels, &cells, x));
        (focus(&line, self.dial, cols), hit)
    }

    /// Rows of the list, at most `size`, with the selected one among them.
    fn list(&mut self, entries: &[Entry], cols: usize, size: usize) -> Vec<(Line, Option<Hit>)> {
        let selected = self.selected(entries).map(Item::key);
        let chosen = |entry: &Entry| match entry {
            Entry::Item(item) => item.is(selected.as_ref()),
            _ => false,
        };
        let size = size.min(entries.len());
        self.page = size.saturating_sub(1).max(1);
        if let Some(at) = entries.iter().position(chosen) {
            // The heading of a group comes with its first row.
            let heads = entries[..at].iter().rev();
            let heads = heads.take_while(|e| matches!(e, Entry::Head(..))).count();
            let top = if size > heads { at - heads } else { at };
            // So does what follows the last row and cannot be selected.
            let after = &entries[at + 1..];
            let last = !after.iter().any(|entry| matches!(entry, Entry::Item(_)));
            let end = if last { entries.len() } else { at + 1 };
            let least = end.saturating_sub(size).min(top);
            self.first = self.first.clamp(least, top);
        }
        self.first = self.first.min(entries.len() - size);
        // A title says more than an ID where only one of them fits.
        let brief = self.kind == Kind::Session && cols < 120;
        let labels = entries.iter().filter_map(|entry| match entry {
            Entry::Item(item) if !item.detail.is_empty() => Some(width(&item.label)),
            _ => None,
        });
        // Leave room for what stands beside the names.
        let column = labels.max().unwrap_or(0).min(cols * 9 / 20);
        let inner = cols.saturating_sub(4);
        let mut shown = &entries[self.first..self.first + size];
        // A heading at the end of the view says nothing without its first row.
        if self.first + size < entries.len() {
            while let [rest @ .., Entry::Head(..) | Entry::Gap] = shown {
                shown = rest;
            }
        }
        shown
            .iter()
            .map(|entry| match entry {
                Entry::Gap => (Line::default(), None),
                Entry::Head(name, about) => {
                    let mut line = Line::new(Ink::Text, "  ");
                    let about = if name.width() + about.width() + 2 <= inner {
                        about.clone()
                    } else {
                        // The name says more than how it is known.
                        about.shorten(inner.saturating_sub(name.width() + 2))
                    };
                    line.append(&ends(name, &about, inner));
                    (line.clip(cols), None)
                }
                Entry::Item(item) => {
                    let on = chosen(entry);
                    let hit = Hit::Item(item.key());
                    (
                        Self::item(item, on, (!brief).then_some(column), cols),
                        Some(hit),
                    )
                }
            })
            .collect()
    }

    /// `column` is the width of the names. Without it the detail stays out.
    fn item(item: &Item, on: bool, column: Option<usize>, cols: usize) -> Line {
        let inner = cols.saturating_sub(4);
        let mark = if on { "\u{25cf}" } else { " " };
        let mut left = Line::new(Ink::Accent, format!("{mark} "));
        let label = printable(&item.label).replace('\n', " ");
        let label = Line::new(if on { Ink::Mark } else { Ink::Text }, label);
        let column = column.filter(|_| !item.detail.is_empty());
        if let Some(column) = column {
            let start = left.width();
            left.append(&label.shorten(column));
            let gap = (start + column + 2).saturating_sub(left.width());
            left.push(Ink::Text, &" ".repeat(gap));
            let detail = printable(&item.detail).replace('\n', " ");
            left.push(if on { Ink::Text } else { Ink::Muted }, &detail);
        } else {
            left.append(&label);
        }
        let apart = if column.is_some() { " " } else { "" };
        let mut right = Line::new(Ink::Muted, printable(&item.meta).replace('\n', " "));
        if item.current {
            if !right.is_empty() {
                right.push(Ink::Muted, "  ");
            }
            right.push(Ink::Added, "\u{2713} current");
        }
        // A name matters more than its size or age.
        if right.width() * 2 > inner {
            right = if item.current {
                Line::new(Ink::Added, "\u{2713}")
            } else {
                Line::default()
            };
        }
        let mut end = Line::new(Ink::Text, if right.is_empty() { "" } else { apart });
        end.append(&right);
        focus(&ends(&left, &end, inner), on, cols)
    }

    /// At most `room` rows of `cols` cells. The parts that only explain go first.
    pub fn rows(&mut self, source: &Source, cols: usize, room: usize) -> Sheet {
        self.hits.clear();
        let sheet = if self.kind == Kind::Effort {
            self.effort_rows(source, cols, room)
        } else {
            self.list_rows(source, cols, room)
        };
        debug_assert!(sheet.rows.len() <= room);
        sheet
    }

    fn hints(&self, pairs: &[(&str, &str)], cols: usize) -> Line {
        let mut line = Line::new(Ink::Muted, "  ");
        match self.note {
            Some(note) => line.push(Ink::Waiting, note),
            None => line.append(&keys(pairs, cols.saturating_sub(4))),
        }
        line.clip(cols)
    }

    fn list_rows(&mut self, source: &Source, cols: usize, room: usize) -> Sheet {
        let entries = self.entries(source);
        let count = entries.iter().filter(|e| matches!(e, Entry::Item(_)));
        let count = count.count();
        let (title, now, about) = match self.kind {
            Kind::Model => {
                let model = source.model.unwrap_or("pending");
                let effort = source.effort.unwrap_or(DEFAULT);
                let now = format!("{model} \u{b7} {effort}");
                (
                    "MODEL",
                    now,
                    "Filter by model or provider, or type a model ID",
                )
            }
            Kind::Session => ("SESSION", String::new(), "Filter by title, ID or folder"),
            _ => ("SKILL", String::new(), "Filter by name or purpose"),
        };
        let selected = self.selected(&entries).map(Item::key);
        let dial = (self.kind == Kind::Model).then(|| {
            let (route, model) = selected.unzip();
            let levels = self.levels(source, model.as_deref(), route.flatten().as_deref());
            let at = self.stop(&levels, source);
            self.dial_row(&levels, at, cols)
        });
        // The list keeps two rows, then the dial comes, then the rest.
        let mut free = room.saturating_sub(2);
        let mut take = |rows: usize| {
            let fits = free >= rows;
            free -= if fits { rows } else { 0 };
            fits
        };
        let dial = dial.filter(|_| take(1));
        let filter = take(1);
        let header = take(1);
        let hints = take(1);
        let line = take(1);
        let air = take(1);
        let most = match self.kind {
            Kind::Model => SHOWN_MODELS,
            _ => SHOWN,
        };
        let size = (free + room.min(2)).min(most);

        let mut rows = Vec::new();
        let mut cursor = None;
        if header {
            rows.push(head(title, &now, cols));
        }
        if filter {
            let mut left = Line::new(Ink::Accent, "\u{25e6} ");
            let place = width("  ") + left.width();
            if self.filter.is_empty() {
                left.push(Ink::Muted, about);
            } else {
                left.push(Ink::Text, &self.filter);
            }
            let total = Line::new(Ink::Muted, count.to_string());
            let mut row = Line::new(Ink::Text, "  ");
            row.append(&ends(&left, &total, cols.saturating_sub(4)));
            let end = place + width(&printable(&self.filter));
            cursor = (!self.dial).then_some((end.min(cols.saturating_sub(1)), rows.len()));
            rows.push(row.clip(cols));
        }
        if air {
            rows.push(Line::default());
        }
        if entries.is_empty() {
            let empty = match self.kind {
                _ if !self.filter.is_empty() => "Nothing matches. Backspace widens the search.",
                Kind::Session => "No earlier conversations yet.",
                Kind::Skill if source.learning => "Asking for the skills\u{2026}",
                Kind::Skill => "No skills here.",
                _ => "No models.",
            };
            if rows.len() < room {
                rows.push(Line::new(Ink::Muted, format!("    {empty}")).clip(cols));
            }
        }
        for (row, hit) in self.list(&entries, cols, size) {
            self.hits.extend(hit.map(|hit| (rows.len(), hit)));
            rows.push(row);
        }
        if line {
            rows.push(hairline(cols));
        }
        if let Some((row, hit)) = dial {
            self.hits.push((rows.len(), hit));
            rows.push(row);
        }
        if hints {
            let verb = match self.kind {
                Kind::Model => "apply",
                Kind::Session => "open",
                _ => "use",
            };
            let mut pairs = vec![("enter", verb), ("esc", "cancel")];
            if self.kind == Kind::Model {
                pairs.insert(0, ("\u{2190}\u{2192}", "effort"));
                pairs.push(("tab", if self.dial { "models" } else { "dial" }));
            }
            if !self.dial {
                pairs.insert(0, ("\u{2191}\u{2193}", "choose"));
            }
            rows.push(self.hints(&pairs, cols));
        }
        Sheet { rows, cursor }
    }

    fn effort_rows(&mut self, source: &Source, cols: usize, room: usize) -> Sheet {
        const X: usize = 4;
        let levels = self.levels(source, source.model, None);
        let at = self.stop(&levels, source);
        let level = levels[at];
        let now = source.effort.unwrap_or(DEFAULT);
        let steps = levels.len() - 1;
        // The last name reaches past its stop.
        let tail = levels[steps].name.len() + 2;
        let gap = (cols.min(GAUGE).saturating_sub(X * 2 + tail + 1) / steps.max(1)).max(2) - 1;
        let (gauge, cells) = Self::gauge(&levels, at, gap);
        let mut names = Line::new(Ink::Text, " ".repeat(X));
        for (n, (level, cells)) in levels.iter().zip(&cells).enumerate() {
            let free = (X + cells.start).saturating_sub(names.width());
            names.push(Ink::Text, &" ".repeat(free));
            names.push(if n == at { Ink::Mark } else { Ink::Muted }, level.name);
            if level.name == now {
                names.push(Ink::Added, " \u{2713}");
            }
        }
        let named = levels.iter().all(|level| level.name.len() + 2 < gap + 1);
        let mut about = Line::new(Ink::Mark, level.name);
        about.push(Ink::Text, &format!("   {}", level.about));
        let trade = level.trade.map(|(speed, depth)| {
            let mut line = Line::new(Ink::Text, "  ");
            for (name, part) in [("speed ", speed), ("   depth ", depth)] {
                line.push(Ink::Muted, name);
                line.push(Ink::Accent, &rule("\u{2501}", part * 2));
                line.push(Ink::Muted, &rule("\u{2500}", (4 - part) * 2));
            }
            line
        });

        let mut free = room.saturating_sub(2);
        let mut take = |rows: usize| {
            let fits = free >= rows;
            free -= if fits { rows } else { 0 };
            fits
        };
        let header = take(1);
        let names = (named && take(1)).then_some(names);
        let hints = take(1);
        let meter = take(1);
        let air = take(3);
        let mut rows = Vec::new();
        if header {
            let model = source.model.unwrap_or("pending");
            rows.push(head("EFFORT", &format!("{model} \u{b7} {now}"), cols));
        }
        if air {
            rows.push(Line::default());
        }
        let hit = Hit::Dial(Self::reach(&levels, &cells, X));
        let mut line = Line::new(Ink::Text, " ".repeat(X));
        line.append(&gauge);
        if room > 1 {
            self.hits.push((rows.len(), hit.clone()));
            rows.push(line.clip(cols));
        }
        if let Some(names) = names {
            self.hits.push((rows.len(), hit));
            rows.push(names.clip(cols));
        }
        if air {
            rows.push(Line::default());
        }
        if room > 0 {
            rows.push(focus(&about, true, cols));
        }
        if meter {
            let mut line = Line::new(Ink::Text, "  ");
            let fixed = Line::new(Ink::Muted, "  speed and depth follow each task");
            line.append(&trade.unwrap_or(fixed));
            rows.push(line.clip(cols));
        }
        if air {
            rows.push(Line::default());
        }
        if hints {
            let jump = format!("1-{}", levels.len());
            let pairs = [
                ("\u{2190}\u{2192}", "adjust"),
                (jump.as_str(), "jump"),
                ("enter", "apply"),
                ("esc", "cancel"),
            ];
            rows.push(self.hints(&pairs, cols));
        }
        Sheet { rows, cursor: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys::protocol::ModelView;

    fn route(provider: &str, name: &str, state: RouteState, ids: &[&str]) -> ModelRoute {
        ModelRoute {
            name: format!("{name} subscription"),
            provider: Some(provider.into()),
            accounts: Vec::new(),
            active: provider == "chatgpt",
            state,
            resets_ms: (state == RouteState::LimitReached).then_some(4_102_444_800_000),
            source: ModelSource::Known,
            setting: None,
            models: ids
                .iter()
                .map(|id| ModelView {
                    id: (*id).into(),
                    window: Some(200_000),
                    efforts: vec!["low".into(), "medium".into(), "high".into()],
                })
                .collect(),
        }
    }

    fn routes() -> Vec<ModelRoute> {
        use RouteState::{LimitReached, Ready};
        vec![
            route("chatgpt", "ChatGPT", Ready, &["gpt-6.2-sol", "shared"]),
            route(
                "claude",
                "Claude",
                LimitReached,
                &["claude-opus-5-6", "opus"],
            ),
            route(
                "antigravity",
                "Antigravity",
                Ready,
                &["gemini-4-neon", "shared"],
            ),
        ]
    }

    fn source(routes: &[ModelRoute]) -> Source<'_> {
        Source {
            next_effort: None,
            model: Some("gpt-6.2-sol"),
            effort: None,
            routes: Some(routes),
            sessions: &[],
            session: "here",
            skills: &[],
            learning: false,
        }
    }

    fn shown(picker: &mut Picker, source: &Source, cols: usize, room: usize) -> Vec<String> {
        let rows = picker.rows(source, cols, room).rows;
        assert!(rows.iter().all(|row| row.width() <= cols), "{rows:?}");
        rows.iter().map(|row| row.text().to_owned()).collect()
    }

    fn row<'a>(rows: &'a [String], part: &str) -> &'a str {
        let found = rows.iter().find(|row| row.contains(part));
        found.unwrap_or_else(|| panic!("no {part} in {rows:#?}"))
    }

    #[test]
    fn every_provider_has_its_own_group_and_badge() {
        let routes = routes();
        let mut picker = Picker::new(Kind::Model);
        for cols in [60, 80, 130] {
            let rows = shown(&mut picker, &source(&routes), cols, 40);
            assert!(row(&rows, "ChatGPT subscription").contains("ready"));
            assert!(row(&rows, "Antigravity subscription").contains("ready"));
            let limited = row(&rows, "Claude subscription");
            assert!(limited.contains("limit reached, resets 21"), "{limited}");
            // A narrow window may only lose the time of day.
            assert!(cols < 80 || !limited.contains('\u{2026}'), "{limited}");
            assert!(row(&rows, "gpt-6.2-sol  ").contains("\u{2713} current"));
        }
    }

    #[test]
    fn the_filter_finds_models_by_name_and_by_provider() {
        let routes = routes();
        let source = source(&routes);
        let mut picker = Picker::new(Kind::Model);
        picker.paste("antigrav");
        let rows = shown(&mut picker, &source, 80, 40);
        row(&rows, "gemini-4-neon");
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("opus") || row.contains("Claude"))
        );
        let enter = KeyEvent::from(KeyCode::Enter);
        let change = |model: &str, provider: Option<&str>| Act::Change {
            model: Some(model.into()),
            effort: Some("default".into()),
            provider: provider.map(Into::into),
        };
        assert_eq!(
            picker.key(enter, &source),
            change("gemini-4-neon", Some("antigravity"))
        );

        // A name that two providers offer goes to the one it stands under.
        let mut picker = Picker::new(Kind::Model);
        picker.paste("shared");
        assert_eq!(picker.key(enter, &source), change("shared", None));
        picker.key(KeyCode::Down.into(), &source);
        assert_eq!(
            picker.key(enter, &source),
            change("shared", Some("antigravity"))
        );
        // Both words count, whichever of the two names they are in.
        let mut picker = Picker::new(Kind::Model);
        picker.paste("claude opus-5");
        let rows = shown(&mut picker, &source, 80, 40);
        row(&rows, "claude-opus-5-6");
        assert!(!rows.iter().any(|row| row.contains("gemini")));
    }

    #[test]
    fn a_short_view_never_ends_with_a_lone_heading() {
        let routes = routes();
        let mut picker = Picker::new(Kind::Model);
        for room in 8..24 {
            let rows = shown(&mut picker, &source(&routes), 80, room);
            for (at, row) in rows.iter().enumerate() {
                if row.contains("Claude subscription") {
                    assert!(rows[at + 1].contains("opus"), "{rows:#?}");
                }
            }
        }
    }
}
