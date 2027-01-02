// SPDX-License-Identifier: AGPL-3.0-only
//! The spaces that somebody opened by talking, or that the judge of the conversation opened
//! beside it. Each has one record in the stream of the person's agent that says what it is for.
//! It rests on the lines it came from, so that withdrawing one of them takes the space back.
use crate::{
    declared::{self, question, standing::Standing},
    program::Failure,
};
use psys_contract::core::{MissedTime, Protocol as Way, Reality, Running, Space};
use psys_kit::seat::CoreSeat;
use psys_outlets::{
    At, Json, Owner,
    canon::{Ending, Event},
    commit::{Claimed, Committed, Proposal, RecordReader, Step, StepKey, Unsure},
    outlets::SourceRef,
    run::WorkerError,
    stream::{EngineId, SPACE},
};
use psys_types::FileRef;
use psys_world::space::{Evidence, Matter, Minutes, board::Reader};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, sync::Arc};

const BRIEF: &str = "clotho_brief";
/// The one matter of a room that was opened this way.
pub(crate) const ASKED: &str = "asked";
/// A record of a space says no more than this in a list.
const LATEST: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    /// Follows the documents of one folder.
    Watch,
    /// Several judge a question apart from each other before they compare.
    Review,
    /// They talk about something that is only supposed.
    WhatIf,
    /// They draft, criticize and revise.
    Workshop,
    /// A story about people who live in it.
    Life,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Watch => "watch",
            Self::Review => "review",
            Self::WhatIf => "what_if",
            Self::Workshop => "workshop",
            Self::Life => "life",
        }
    }

    /// Whether members talk about a question in it.
    pub fn is_room(self) -> bool {
        matches!(self, Self::Review | Self::WhatIf | Self::Workshop)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum By {
    Person,
    /// Nobody asked for it, so it only ever supposes.
    Judge,
}

/// A picture or another file that came with a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shown {
    sha256: String,
    size: u64,
    mime: String,
    name: String,
}

impl From<FileRef> for Shown {
    fn from(file: FileRef) -> Self {
        Self {
            sha256: file.sha256,
            size: file.size,
            mime: file.mime,
            name: file.name,
        }
    }
}

/// One thing that the members look at.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Piece {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    files: Vec<Shown>,
    /// The line or the version it was taken from.
    source: (String, u64),
}

impl Piece {
    pub fn new(text: impl Into<String>, files: Vec<FileRef>, source: &SourceRef) -> Self {
        Self {
            text: text.into(),
            files: files.into_iter().map(Into::into).collect(),
            source: (source.id.clone(), source.revision),
        }
    }

    /// Whether it comes with a picture or another file.
    pub fn shows(&self) -> bool {
        !self.files.is_empty()
    }

    pub fn source(&self) -> SourceRef {
        named(&self.source)
    }

    fn files(&self) -> Vec<FileRef> {
        let files = self.files.iter().map(|file| FileRef {
            sha256: file.sha256.clone(),
            size: file.size,
            mime: file.mime.clone(),
            name: file.name.clone(),
        });
        files.collect()
    }
}

fn named((id, revision): &(String, u64)) -> SourceRef {
    SourceRef {
        id: id.clone(),
        revision: *revision,
    }
}

/// What an opened space is for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Brief {
    pub id: String,
    pub kind: Kind,
    pub by: By,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub question: String,
    /// The lines or versions that the question itself was taken from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub from: Vec<(String, u64)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Piece>,
    /// Whether it goes on with the window closed. A talk about a question always does, until it
    /// is over.
    #[serde(default)]
    pub always_on: bool,
    /// What a watch follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Who lives in a story, and where.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub people: Option<Value>,
}

/// Tells one agent from another where a whole name does not fit.
pub(crate) fn short_name(home: &Owner) -> String {
    let words = json!([home.product(), home.person(), home.agent()]).to_string();
    base16ct::lower::encode_string(&Sha256::digest(words)[..6])
}

/// A name for what these words open, the same for the same words of the same agent.
pub(crate) fn id(kind: Kind, home: &Owner, words: &str) -> String {
    let words = format!("{}/{words}", short_name(home));
    let digest = base16ct::lower::encode_string(&Sha256::digest(words)[..4]);
    format!("{}-{digest}", kind.name().replace('_', "-"))
}

/// Whether [`id`] made this name, also for another agent, whose catalog is not read here.
pub(crate) fn is_opened(name: &str) -> bool {
    let kinds = [
        Kind::Watch,
        Kind::Review,
        Kind::WhatIf,
        Kind::Workshop,
        Kind::Life,
    ];
    kinds.iter().any(|kind| {
        let rest = name.strip_prefix(&kind.name().replace('_', "-"));
        let rest = rest.and_then(|rest| rest.strip_prefix('-'));
        // One that was opened again has a number behind it.
        let digest = rest.and_then(|rest| rest.split('-').next());
        digest.is_some_and(|d| d.len() == 8 && d.bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

impl Brief {
    pub fn supposes(&self) -> bool {
        self.kind == Kind::WhatIf || self.by == By::Judge
    }

    pub fn reality(&self) -> Reality {
        match self.kind {
            Kind::Life => Reality::Fiction,
            _ if self.supposes() => Reality::Hypothetical,
            _ => Reality::Real,
        }
    }

    /// The space as a product would have declared it.
    pub fn space(&self) -> Space {
        let goes_on = self.always_on || self.kind.is_room();
        Space {
            id: self.id.clone(),
            reality: self.reality(),
            protocol: match self.kind {
                Kind::Watch => Way::Observe,
                Kind::Review => Way::BlindRound,
                Kind::WhatIf | Kind::Life => Way::Turns,
                Kind::Workshop => Way::DraftCritiqueRevise,
            },
            on: true,
            withdrawal: None,
            missed_time: MissedTime::Once,
            run: Some(match goes_on {
                true => Running::AlwaysOn,
                false => Running::WhenOpen,
            }),
            limit: None,
            models: BTreeMap::new(),
        }
    }

    /// The name under which the question, and with it the whole brief, can be withdrawn.
    pub fn source(&self, home: &Owner) -> SourceRef {
        SourceRef {
            id: source(&self.id, home),
            revision: 1,
        }
    }

    /// What the members of a room are asked, resting on the record of this brief. So whatever
    /// takes the brief back takes the talk along. `None` for a space without a question.
    fn matter(&self, record: SourceRef, members: &[String], at: At) -> Option<Matter> {
        if !self.kind.is_room() {
            return None;
        }
        // Dealt out, so that they do not all say the same. What is too little to deal all see.
        let deal = self.evidence.len() >= members.len();
        let evidence = self.evidence.iter().enumerate();
        let evidence = evidence.map(|(n, piece)| Evidence {
            id: format!("e{}", n + 1),
            source: piece.source(),
            text: piece.text.clone(),
            to: match deal {
                true => vec![members[n % members.len()].clone()],
                false => vec![],
            },
            files: piece.files(),
        });
        Some(Matter {
            id: ASKED.into(),
            at,
            by: None,
            question: self.question.clone(),
            source: Some(record),
            evidence: evidence.collect(),
            cause: None,
        })
    }
}

/// See [`Brief::source`].
pub(crate) fn source(id: &str, home: &Owner) -> String {
    question::source(&format!("{SPACE}{id}"), home, ASKED, "question")
}

/// One of them, with the time at which it was opened.
#[derive(Clone, Debug)]
pub(crate) struct Opened {
    /// The number of its record.
    pub seq: u64,
    pub at: At,
    pub brief: Brief,
}

impl Opened {
    /// See [`Brief::matter`].
    pub fn matter(&self, members: &[String]) -> Option<Matter> {
        self.brief.matter(record(self.seq), members, self.at)
    }
}

/// A record of the seat, as what others rest on.
pub(crate) fn record(seq: u64) -> SourceRef {
    SourceRef {
        id: format!("record:{seq}"),
        revision: 1,
    }
}

fn failed() -> Unsure {
    Unsure("the space was not written".into())
}

/// Every space that stands because somebody opened it in a conversation.
#[derive(Clone)]
pub(crate) struct Catalog {
    pub seat: Arc<dyn CoreSeat>,
    /// Who the conversation is with.
    pub home: Owner,
}

impl Catalog {
    /// In the order in which they were opened, without those that were withdrawn.
    pub async fn all(&self) -> Result<Vec<Opened>, Unsure> {
        let (mut all, mut after) = (vec![], 0);
        loop {
            let engine = EngineId::Clotho.name();
            let page = RecordReader::read(self.seat.as_ref(), engine, &self.home, after, 256).await;
            let page = page?;
            let Some(last) = page.last() else {
                return Ok(all);
            };
            after = last.seq;
            let briefs = page.iter().filter(|record| record.proposal.kind == BRIEF);
            all.extend(briefs.filter_map(|record| {
                // A later version may know more kinds. Its spaces wait for it.
                let brief = serde_json::from_str(&record.proposal.body.0).ok()?;
                let at = record.proposal.at;
                let seq = record.seq;
                Some(Opened { seq, at, brief })
            }));
        }
    }

    /// Whether the person stopped or forgot it.
    pub async fn ended(&self, id: &str) -> Result<Option<Ending>, Unsure> {
        let owner = declared::owner(id, &self.home).map_err(|why| Unsure(why.1))?;
        let known = Standing::read(self.seat.as_ref(), &owner).await?;
        Ok(known.ended.map(|(_, how)| how))
    }

    /// Writes it down and opens its stream. `false` if the same was opened before, also if it
    /// was forgotten since.
    pub async fn open(&self, brief: &Brief, now: At) -> Result<bool, Unsure> {
        let fresh = self.write(brief, now).await?;
        if fresh {
            let wrong = |why: Failure| Unsure(why.1);
            let stream = declared::owner(&brief.id, &self.home).map_err(wrong)?;
            let space = brief.space();
            let opened = declared::open(self.seat.as_ref(), &space, &stream, now).await;
            opened.map_err(wrong)?;
        }
        Ok(fresh)
    }

    async fn write(&self, brief: &Brief, now: At) -> Result<bool, Unsure> {
        let engine = EngineId::Clotho.name();
        self.seat.start(engine).await?;
        let mut made_from = vec![brief.source(&self.home)];
        let from = brief.from.iter().map(named);
        for source in from.chain(brief.evidence.iter().map(Piece::source)) {
            if !made_from.contains(&source) {
                made_from.push(source);
            }
        }
        let proposal = Proposal {
            kind: BRIEF.into(),
            at: now,
            body: Json(json!(brief).to_string()),
            made_from,
        };
        for _ in 0..50 {
            let step = Step {
                engine: engine.into(),
                owner: self.home.clone(),
                key: StepKey(format!("brief/{}", brief.id)),
                basis: vec![],
                seen: None,
            };
            let claim = match self.seat.claim(step, now, 5_000, u8::MAX).await? {
                Claimed::Already => return Ok(false),
                Claimed::Yours(claim) | Claimed::GiveUp(claim) => claim,
                Claimed::Held(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    continue;
                }
                Claimed::No(_) => return Err(failed()),
            };
            return match self.seat.commit(claim, vec![proposal]).await? {
                Committed::Written(_) => Ok(true),
                Committed::Already(_) => Ok(false),
                Committed::Refused(_) => Err(failed()),
            };
        }
        Err(failed())
    }

    /// The names of those that have something left to do with every window closed.
    pub async fn unfinished(&self) -> Result<Vec<String>, Unsure> {
        let mut left = vec![];
        for one in self.all().await? {
            let brief = &one.brief;
            if self.ended(&brief.id).await?.is_some() {
                continue;
            }
            if brief.always_on || brief.kind.is_room() && !self.look(&brief.space()).await?.over {
                left.push(brief.id.clone());
            }
        }
        Ok(left)
    }

    /// Whether a watch stands that goes on with every window closed.
    pub async fn always_on(&self) -> Result<bool, Unsure> {
        for one in self.all().await? {
            if one.brief.always_on && self.ended(&one.brief.id).await?.is_none() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// How one space stands and what it came to last.
    pub async fn look(&self, space: &Space) -> Result<Look, Unsure> {
        let unread = |why: WorkerError| Unsure(why.0);
        let wrong = |why: Failure| Unsure(why.1);
        let stream = declared::owner(&space.id, &self.home).map_err(wrong)?;
        let known = Standing::read(self.seat.as_ref(), &stream).await?;
        let ended = known.ended.map(|(_, how)| how);
        let of = declared::space(space, 20).map_err(wrong)?;
        let seat = self.seat.clone();
        let (mut items, mut over) = (vec![], false);
        match (space.reality, space.protocol) {
            (Reality::Real, Way::Observe) => {
                let pinned = Reader::new(of, stream, seat).newest().await;
                let mut pinned = pinned.map_err(unread)?;
                pinned.sort_by_key(|one| std::cmp::Reverse(one.since));
                items.extend(pinned.iter().filter_map(|one| {
                    let (_, grasp) = one.grasp.as_ref()?;
                    let text = format!("{}: {} ({})", one.title, grasp.gist.trim(), one.address);
                    Some((one.since, text))
                }));
            }
            (Reality::Fiction, _) => items = self.events(&stream).await?,
            (_, Way::Observe) => {}
            _ => {
                let all = Minutes::new(of, stream, seat).all().await.map_err(unread)?;
                over = !all.is_empty() && all.iter().all(|one| one.end.is_some());
                items.extend(all.iter().rev().map(|one| {
                    let question = one.question.as_deref().unwrap_or(&one.matter);
                    let text = match &one.end {
                        None => format!("{question} (still talking)"),
                        Some(end) => super::minutes::words(end)
                            .unwrap_or_else(|| format!("{question} (the room gave up)")),
                    };
                    (one.at, text)
                }));
            }
        }
        Ok(Look { ended, over, items })
    }
}

impl Catalog {
    /// What happened in a story, the latest first.
    async fn events(&self, stream: &Owner) -> Result<Vec<(At, String)>, Unsure> {
        let (mut all, mut after) = (vec![], 0);
        loop {
            let engine = EngineId::Clotho.name();
            let page = RecordReader::read(self.seat.as_ref(), engine, stream, after, 1024).await?;
            let Some(last) = page.last() else {
                all.reverse();
                return Ok(all);
            };
            after = last.seq;
            all.extend(page.iter().filter_map(|record| {
                let proposal = &record.proposal;
                let event = Event::read(&proposal.kind, &proposal.body)?;
                match event.ok()? {
                    Event::SpaceEvent(event) => Some((proposal.at, event.text)),
                    _ => None,
                }
            }));
        }
    }
}

/// What [`Catalog::look`] found.
pub(crate) struct Look {
    pub ended: Option<Ending>,
    /// Whether nothing that was asked is open any more.
    pub over: bool,
    /// The latest first, each with its time.
    pub items: Vec<(At, String)>,
}

impl SpaceView {
    /// Whether it watches or talks now.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self.state.as_str(), "watching" | "running")
    }
}

impl Look {
    fn state(&self, space: &Space) -> &'static str {
        match self.ended {
            Some(Ending::Forgotten) => "forgotten",
            Some(Ending::Stopped) => "stopped",
            None if self.over => "finished",
            None if space.protocol == Way::Observe => "watching",
            None => "running",
        }
    }
}

/// One space for somebody who looks at all of them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceView {
    pub id: String,
    pub title: String,
    /// `watch`, `review`, `what_if`, `workshop` or `life`.
    pub kind: String,
    /// `real`, `hypothetical` or `fiction`.
    pub reality: String,
    /// `watching`, `running`, `finished`, `stopped`, or `resting` for a watch that goes on once
    /// a conversation opens in its folder.
    pub state: String,
    /// `product`, `person` or `judge`.
    pub opened_by: String,
    #[serde(default)]
    pub always_on: bool,
    /// What a watch follows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// What it came to last, in a few words, and when, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_ms: Option<u64>,
}

fn kind(space: &Space) -> &'static str {
    match (space.reality, space.protocol) {
        (_, Way::Observe) => "watch",
        (Reality::Fiction, _) => "life",
        (_, Way::DraftCritiqueRevise) => "workshop",
        (Reality::Hypothetical, _) => "what_if",
        (Reality::Real, _) => "review",
    }
}

fn reality(of: Reality) -> &'static str {
    match of {
        Reality::Real => "real",
        Reality::Hypothetical => "hypothetical",
        Reality::Fiction => "fiction",
    }
}

/// The text on one line, cut where a list would become hard to read.
pub(crate) fn short(text: &str, most: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

/// All spaces of one conversation: what the product declares, the folder that is followed and
/// whatever was opened by talking.
pub(crate) struct Everything {
    pub catalog: Catalog,
    /// Those that no conversation opened.
    pub given: Vec<Space>,
    pub folder: String,
}

impl Everything {
    async fn view(
        &self,
        space: &Space,
        brief: Option<&Brief>,
    ) -> Result<(SpaceView, Look), Unsure> {
        let look = self.catalog.look(space).await?;
        let here = Path::new(&self.folder);
        let rests = brief.is_some_and(|brief| !is_here(brief, Some(here)));
        let title = match brief {
            Some(brief) => brief.title.clone(),
            None if declared::follows(&space.id, here) => self.folder.clone(),
            None => space.id.clone(),
        };
        let view = SpaceView {
            id: space.id.clone(),
            title,
            kind: brief.map_or(kind(space), |brief| brief.kind.name()).into(),
            reality: reality(space.reality).into(),
            state: match look.state(space) {
                "watching" if rests => "resting",
                state => state,
            }
            .into(),
            opened_by: match brief.map(|brief| brief.by) {
                None => "product",
                Some(By::Person) => "person",
                Some(By::Judge) => "judge",
            }
            .into(),
            always_on: match brief {
                Some(brief) => brief.always_on,
                None => space.run == Some(Running::AlwaysOn),
            },
            folder: match brief {
                Some(brief) => brief.folder.clone(),
                None => (space.protocol == Way::Observe).then(|| self.folder.clone()),
            },
            latest: look.items.first().map(|(_, text)| short(text, LATEST)),
            latest_ms: look.items.first().map(|(at, _)| at.0),
        };
        Ok((view, look))
    }

    pub async fn list(&self) -> Result<Vec<SpaceView>, Unsure> {
        let mut all = vec![];
        for space in &self.given {
            all.push(self.view(space, None).await?.0);
        }
        for one in self.catalog.all().await? {
            all.push(self.view(&one.brief.space(), Some(&one.brief)).await?.0);
        }
        all.retain(|one| one.state != "forgotten");
        Ok(all)
    }

    /// One of them with what it was asked and what it found, the latest first.
    pub async fn show(&self, id: &str) -> Result<Option<Value>, Unsure> {
        let opened = self.catalog.all().await?;
        let brief = opened.iter().find(|one| one.brief.id == id);
        let given = self.given.iter().find(|space| space.id == id);
        let (view, look) = match (given, brief) {
            (Some(space), _) => self.view(space, None).await?,
            (None, Some(one)) => self.view(&one.brief.space(), Some(&one.brief)).await?,
            (None, None) => return Ok(None),
        };
        let mut all = json!(view);
        let found = look.items.iter().take(20);
        all["found"] = found
            .map(|(at, text)| json!({"at":at.0,"text":text}))
            .collect();
        if let Some(one) = brief {
            all["opened_at"] = json!(one.at.0);
            if !one.brief.question.is_empty() {
                all["question"] = json!(one.brief.question);
                let evidence = one.brief.evidence.iter().map(|piece| &piece.text);
                all["evidence"] = json!(evidence.collect::<Vec<_>>());
            }
        }
        all["records"] = json!(super::minutes::address(id));
        Ok(Some(all))
    }
}

/// Whether a watch belongs to the folder that is open here.
pub(crate) fn is_here(brief: &Brief, folder: Option<&Path>) -> bool {
    let own = brief.folder.as_deref().map(Path::new);
    brief.always_on || own.is_none() || own == folder
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_contract::core::Withdrawal;

    fn line(number: u64) -> SourceRef {
        SourceRef {
            id: format!("line/{number}"),
            revision: 1,
        }
    }

    fn agent(name: &str) -> Owner {
        Owner::new("psyche", "local", name).unwrap()
    }

    fn brief(kind: Kind, by: By) -> Brief {
        Brief {
            id: id(kind, &agent("core"), "Do we move?"),
            kind,
            by,
            title: "The move".into(),
            question: "Do we move?".into(),
            from: vec![],
            evidence: vec![
                Piece::new("The fee ends on the 15th.", vec![], &line(1)),
                Piece::new("The contract says the 30th.", vec![], &line(1)),
                Piece::new("The new place is free now.", vec![], &line(2)),
            ],
            always_on: false,
            folder: None,
            people: None,
        }
    }

    #[test]
    fn what_nobody_asked_for_only_supposes() {
        let review = brief(Kind::Review, By::Person);
        assert_eq!(review.reality(), Reality::Real);
        assert_eq!(review.space().withdrawal(), Withdrawal::RemoveDerived);
        for supposed in [
            brief(Kind::WhatIf, By::Person),
            brief(Kind::Review, By::Judge),
        ] {
            assert_eq!(supposed.reality(), Reality::Hypothetical);
            // A talk goes on until it is over, whoever closes the window.
            assert_eq!(supposed.space().run, Some(Running::AlwaysOn));
        }
        assert_eq!(brief(Kind::Life, By::Person).reality(), Reality::Fiction);
    }

    #[test]
    fn the_evidence_is_dealt_out_and_keeps_its_line() {
        let members = ["first".to_owned(), "second".to_owned()];
        let one = brief(Kind::Review, By::Judge);
        let matter = one.matter(record(7), &members, At(5)).unwrap();
        let to: Vec<_> = matter.evidence.iter().map(|e| e.to[0].as_str()).collect();
        assert_eq!(to, ["first", "second", "first"]);
        assert_eq!(matter.evidence[2].source, line(2));
        assert_eq!(matter.source, Some(record(7)));
        psys_world::space::check(&[one.matter(record(7), &members, At(5)).unwrap()], &members)
            .unwrap();
        // The same words are the same space.
        assert_eq!(one.id, id(Kind::Review, &agent("core"), "Do we move?"));
        assert!(is_opened(&one.id) && is_opened("what-if-1a2b3c4d-2"));
        assert!(!is_opened("review-board") && !is_opened("desk"));
        // Another agent has a space of its own for them.
        assert_ne!(one.id, id(Kind::Review, &agent("second"), "Do we move?"));
        assert!(
            brief(Kind::Watch, By::Person)
                .matter(record(7), &members, At(5))
                .is_none()
        );
    }

    #[test]
    fn a_line_of_a_list_is_cut_between_characters() {
        assert_eq!(short(" a\n b ", 9), "a b");
        assert_eq!(short("가나다라", 2), "가나…");
    }
}
