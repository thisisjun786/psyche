// SPDX-License-Identifier: AGPL-3.0-only
//! What World records and what those records add up to. No other file defines a
//! recorded shape. Times are epoch milliseconds, supplied by the caller.
use psys_outlets::{Owner, outlets::SourceRef, run::CallProfile};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type AgentId = String;
pub type PlaceId = String;
pub type Ms = u64;
/// The number the commit seat gave a record.
pub type Seq = u64;
/// `<step key>#<n>`. Known before the commit, so it survives a restart.
pub type PlanId = String;
pub type MatterId = String;
/// `meet/<ms>/<a>+<b>`, the prefix of every step key of one meeting. Nobody is in two
/// encounters of one instant, so the two it began with name a group as well.
pub type MeetingId = String;

/// Version of every recorded body. A reader stops at one it does not know.
pub const VERSION: u32 = 2;

// ---- The setting: supplied by the product, the same after a restart ----

#[derive(Clone, Debug)]
pub struct Setting {
    /// Agent `world`. Every step and record belongs to it.
    pub owner: Owner,
    /// The model settings of every step.
    pub profile: CallProfile,
    /// No day starts before this.
    pub begin: Ms,
    /// Converts the local minutes below to instants. A recorded instant never moves.
    pub utc_offset_min: i32,
    pub cast: Vec<Character>,
    pub places: Vec<Place>,
    /// Symmetric. A missing pair takes `rules.travel_min`.
    pub travel_min: Vec<(PlaceId, PlaceId, u32)>,
    pub ties: Vec<Tie>,
    pub seeds: Vec<Seed>,
    pub promises: Vec<Promise>,
    pub rules: Rules,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Character {
    pub id: AgentId,
    pub name: String,
    pub home: PlaceId,
    /// What they know before the first day. Nobody else is assumed to know it.
    #[serde(default)]
    pub knows: Vec<String>,
    /// What they hope to get out of a talk. They may say it and explain it, so nothing here
    /// is protected: what must stay hidden belongs in `secrets`.
    #[serde(default)]
    pub wants: Vec<String>,
    /// What they keep from everyone. Someone they have never talked with cannot get it out of
    /// them: until then a talk only tells them that there is something.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Usual local minutes of the day. A bedtime below the waking time is after midnight.
    pub wakes: u32,
    pub sleeps: u32,
    /// Someone else speaks for them. They have no day here and are met only when they call.
    #[serde(default)]
    pub outside: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub id: PlaceId,
    pub name: String,
    /// Local minutes of the day. An end before the start is after midnight.
    /// Empty means always open.
    #[serde(default)]
    pub open: Vec<(u32, u32)>,
}

/// How things stood before the first record. It has no cause to trace.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tie {
    pub from: AgentId,
    pub toward: AgentId,
    pub unsettled: Option<String>,
}

/// Something a character already wants on their given day, counted from 0.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seed {
    pub agent: AgentId,
    pub day: u32,
    pub aim: String,
}

/// An agreement that already stood when the first day began.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Promise {
    pub agents: Vec<AgentId>,
    pub aim: String,
    pub next: Next,
    pub since: Ms,
}

/// What reaches World from outside. The caller supplies all of it on every wake,
/// and the record of each one keeps it from counting twice.
#[derive(Clone, Debug, PartialEq)]
pub enum Outside {
    /// For everyone to read, or only for the characters in `to`.
    Words {
        source: SourceRef,
        author: String,
        to: Vec<AgentId>,
        text: String,
        at: Ms,
    },
    Talked {
        agent: AgentId,
        source: SourceRef,
        until: Ms,
    },
}

impl Outside {
    pub(crate) fn source(&self) -> &SourceRef {
        match self {
            Self::Words { source, .. } | Self::Talked { source, .. } => source,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Rules {
    /// An attempt that ended longer ago than this is not judged any more.
    pub grace_ms: Ms,
    pub travel_min: u32,
    pub min_sleep_ms: Ms,
    /// Turns in one meeting.
    pub turns: u32,
    /// Waking periods a missed plan may go unanswered.
    pub lapse_days: u32,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            grace_ms: 2 * 3_600_000,
            travel_min: 15,
            min_sleep_ms: 5 * 3_600_000,
            turns: 20,
            lapse_days: 3,
        }
    }
}

impl Setting {
    pub(crate) fn person(&self, id: &str) -> Option<&Character> {
        self.cast.iter().find(|c| c.id == id)
    }

    pub(crate) fn place(&self, id: &str) -> Option<&Place> {
        self.places.iter().find(|p| p.id == id)
    }

    pub(crate) fn travel(&self, a: &str, b: &str) -> Ms {
        if a == b {
            return 0;
        }
        let minutes = self
            .travel_min
            .iter()
            .find(|(x, y, _)| (x == a && y == b) || (x == b && y == a))
            .map_or(self.rules.travel_min, |(_, _, minutes)| *minutes);
        Ms::from(minutes) * 60_000
    }

    /// Local minute of the day, 0 to 1439.
    pub(crate) fn minute(&self, at: Ms) -> u32 {
        let local = (at / 60_000) as i64 + i64::from(self.utc_offset_min);
        local.rem_euclid(1440) as u32
    }

    /// Local days since 1970-01-01.
    pub(crate) fn day(&self, at: Ms) -> i128 {
        (i128::from(at / 60_000) + i128::from(self.utc_offset_min)).div_euclid(1440)
    }

    /// An instant as a character reads it: `2026-03-02 Monday 07:30`.
    pub(crate) fn stamp(&self, at: Ms) -> String {
        const WEEK: [&str; 7] = [
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
            "Monday",
            "Tuesday",
            "Wednesday",
        ];
        let (day, minute) = (self.day(at), self.minute(at));
        let weekday = WEEK[day.rem_euclid(7) as usize];
        format!(
            "{} {weekday} {:02}:{:02}",
            date(day),
            minute / 60,
            minute % 60
        )
    }

    /// The first instant after `after` at this local minute.
    pub(crate) fn upcoming(&self, after: Ms, minute: u32) -> Ms {
        let start = after - after % 60_000;
        let ahead = (minute + 1440 - self.minute(after)) % 1440;
        start + Ms::from(if ahead == 0 { 1440 } else { ahead }) * 60_000
    }
}

/// The date of a day counted from 1970-01-01. Gregorian cycles that start in
/// March put the leap day at the end of the year.
pub(crate) fn date(day: i128) -> String {
    let days = day + 719_468;
    let era = days.div_euclid(146_097);
    let d = days.rem_euclid(146_097);
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let ordinal = d - (365 * y + y / 4 - y / 100);
    let m = (5 * ordinal + 2) / 153;
    let day = ordinal - (153 * m + 2) / 5 + 1;
    let month = (m + 2) % 12 + 1;
    let year = era * 400 + y + i128::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

// ---- The records ----

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Body {
    Wake(Wake),
    Rethink(Rethink),
    Tick(Tick),
    Chat(Chat),
    Open(Open),
    Turn(Turn),
    Close(Close),
    Sleep(Sleep),
    In(In),
    Talked(Talked),
    Gap(Gap),
}

/// One character's intentions for a day. Nothing here has happened yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Wake {
    pub agent: AgentId,
    /// This character's nth waking period, from 0.
    pub day: u32,
    pub at: Ms,
    /// When they mean to sleep.
    pub until: Ms,
    pub tries: Vec<Attempt>,
    pub plans: Vec<PlanMove>,
    /// Posts that were shown, whether or not they were answered.
    pub read: Vec<Seq>,
    pub comments: Vec<Comment>,
    /// The model gave no usable answer. The day has no attempts.
    pub gave_up: bool,
}

/// The rest of a day, decided again after words from outside reached someone awake.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rethink {
    pub agent: AgentId,
    pub day: u32,
    pub at: Ms,
    /// The words that were taken in.
    pub about: Vec<Seq>,
    /// Replaces every attempt not judged yet.
    pub tries: Vec<Attempt>,
    pub plans: Vec<PlanMove>,
    /// The model gave no usable answer. `tries` repeats what stood.
    pub gave_up: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub at: Ms,
    pub until: Ms,
    pub place: PlaceId,
    pub what: String,
    /// Whom they go there to see.
    pub with: Vec<AgentId>,
    pub plan: Option<PlanId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case")]
pub enum PlanMove {
    /// A plan of one's own. A shared one exists only through an accepted offer.
    New {
        aim: String,
        next: Option<Next>,
    },
    Next {
        plan: PlanId,
        next: Next,
    },
    /// Other words for a step, as long as it still stands. Nothing moves and nobody is told.
    Worded {
        plan: PlanId,
        step: Next,
        what: String,
    },
    /// Counts only if an attempt for this plan was judged to have happened.
    Done {
        plan: PlanId,
    },
    Drop {
        plan: PlanId,
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Next {
    pub at: Ms,
    pub place: PlaceId,
    pub what: String,
}

impl Next {
    pub(super) fn is(&self, a: &Attempt) -> bool {
        (self.at, &self.place, &self.what) == (a.at, &a.place, &a.what)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Comment {
    pub post: Seq,
    pub text: String,
}

/// Code's verdict on every attempt that starts at one instant, together, so that
/// two people who set out at the same time are judged by the same world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    pub at: Ms,
    pub verdicts: Vec<Verdict>,
    /// Who was at the same place, from this instant.
    pub sights: Vec<Sight>,
    /// The sights that lead to an exchange, at most one for a character.
    pub encounters: Vec<Encounter>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub agent: AgentId,
    pub attempt: Attempt,
    pub result: Outcome,
    /// People they came to see who were not there.
    pub missed: Vec<AgentId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Went,
    Closed,
    TooFar,
    UnknownPlace,
    /// Asleep, or still in something that has not ended.
    NotFree,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sight {
    pub place: PlaceId,
    pub agents: Vec<AgentId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Encounter {
    pub place: PlaceId,
    /// Sorted by id.
    pub agents: [AgentId; 2],
    pub why: Meaning,
    /// Who came there to see the other, whatever `why` says. The first id if both did.
    pub sought_by: Option<AgentId>,
    /// Others who came to see someone in this talk and take part in it. Only a talk that is
    /// spoken turn by turn has any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<AgentId>,
}

impl Encounter {
    /// Everyone in it.
    pub fn people(&self) -> impl Iterator<Item = &AgentId> + Clone {
        self.agents.iter().chain(&self.joined)
    }

    /// Everyone in it but one.
    pub fn others<'a>(&'a self, agent: &'a str) -> impl Iterator<Item = &'a AgentId> + Clone {
        self.people().filter(move |id| *id != agent)
    }

    /// Whether three or more take part.
    pub fn group(&self) -> bool {
        !self.joined.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Meaning {
    /// Told in one light step, at most once a day for a pair. The others are
    /// spoken turn by turn.
    Everyday,
    First,
    Unsettled,
    Sought,
}

/// An everyday exchange, written for both at once. It moves no plan by itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chat {
    pub meeting: MeetingId,
    pub at: Ms,
    pub until: Ms,
    pub encounter: Encounter,
    /// Absent after a give-up. They only saw each other.
    pub what: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Open {
    pub meeting: MeetingId,
    pub at: Ms,
    pub encounter: Encounter,
    /// False when one of them turned out not to be free. They only saw each other.
    pub held: bool,
}

/// One person's turn. `words` is absent when the model gave no usable answer.
/// Read only while the meeting is open.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Turn {
    pub meeting: MeetingId,
    pub n: u32,
    pub agent: AgentId,
    pub words: Option<Words>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Words {
    pub say: String,
    /// What the speaker does. It cannot decide what the other does or feels.
    pub does: Option<String>,
    pub offer: Option<Offer>,
    /// Only the other's yes to an open offer makes it an agreement. An offer
    /// without an answer was declined.
    pub answer: Option<Answer>,
    /// Records the speaker knows and is telling about.
    pub mentions: Vec<Seq>,
    /// Everyone else still gets one last turn.
    pub leaves: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    /// A plan the two already share, to be moved or ended. None starts a new one.
    #[serde(default)]
    pub plan: Option<PlanId>,
    pub aim: String,
    pub next: Option<Next>,
    /// Let go of `plan` together.
    #[serde(default)]
    pub over: bool,
    /// Set when it was read from the lines of a talk with a guest, who has no other way to offer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub basis: Option<Basis>,
}

/// The lines an offer in a guest's talk rests on. Taking one of them back takes the offer too.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Basis {
    /// Who put it forward. Code takes it from the line, never from a model's account.
    pub by: AgentId,
    /// The turn in which it was put forward, or in which an earlier one was settled.
    pub line: u32,
    /// The turn in which the other said yes. A promise binds its speaker without one.
    pub yes: Option<u32>,
    /// It ended because it was done, not because it was let go.
    #[serde(default)]
    pub kept: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    /// The number of the turn that made the offer.
    pub offer: u32,
    pub yes: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Close {
    pub meeting: MeetingId,
    pub at: Ms,
    pub until: Ms,
    pub ending: Ending,
    /// One or two sentences both would call true. Absent after a give-up.
    pub what: Option<String>,
    /// From the turns, by code.
    pub agreed: Vec<Offer>,
    /// What one of them put forward in a talk with a guest and the other has not accepted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proposed: Vec<Offer>,
    /// Who took part beside the two in the meeting's id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<AgentId>,
    pub sides: Vec<Side>,
}

/// A meeting in which nobody spoke is never recorded as one that went well.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    Left,
    /// `rules.turns` was reached.
    Limit,
    /// As many turns in a row as there are people brought no usable answer.
    Silent,
}

/// A participant’s account of what was said and what remains unresolved.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Side {
    pub agent: AgentId,
    /// How they had come to speak to the other by the end, described and never quoted. It is
    /// told once to whoever keeps their voice, and nothing here reads it again.
    #[serde(default, alias = "manner", skip_serializing_if = "Option::is_none")]
    pub spoke: Option<String>,
    /// What this showed them about themselves for good, rarely. It is told once like `spoke`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub took: Option<String>,
    /// What they said about their own life. Bedtime must not contradict it.
    pub told: Vec<String>,
    pub heard: Vec<Heard>,
    pub matters: Vec<MatterMove>,
}

/// The teller's version. The record it is about may say something else.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Heard {
    pub from: AgentId,
    pub about: Seq,
    pub text: String,
}

/// Whoever opened a matter is the only one who can settle it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "move", rename_all = "snake_case")]
pub enum MatterMove {
    Open { toward: AgentId, text: String },
    Settle { matter: MatterId },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sleep {
    pub agent: AgentId,
    pub day: u32,
    pub at: Ms,
    pub next_wake: Ms,
    pub went: Vec<Went>,
    pub summary: Option<String>,
    pub post: Option<String>,
    pub matters: Vec<MatterMove>,
}

/// How something the tick let happen turned out, in the character's words.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Went {
    pub tick: Seq,
    pub text: String,
}

/// Words from outside. The source can be withdrawn, and takes this with it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct In {
    pub source: String,
    pub revision: u64,
    pub author: String,
    /// Empty for a post on the timeline.
    pub to: Vec<AgentId>,
    pub text: String,
    pub at: Ms,
}

/// That a character talked with the person, never what about.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Talked {
    pub agent: AgentId,
    pub until: Ms,
}

/// World did not run. Nothing is made up for this time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub from: Ms,
    pub to: Ms,
}

// ---- What the records add up to. Each part changes only its own field. ----

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Life {
    /// The last record applied.
    pub seq: Seq,
    /// World time. It never goes back.
    pub now: Ms,
    /// `clock`: the last instant judged. It was judged once, for everyone.
    pub judged: Option<Ms>,
    /// `clock`
    pub days: BTreeMap<AgentId, DayState>,
    /// `clock`: keys of the outside items already recorded.
    pub outside: BTreeSet<String>,
    /// `clock`: the end of the latest talk with the person each character has told of.
    pub talked: BTreeMap<AgentId, Ms>,
    /// `clock`: words that reached someone awake who has not thought about them.
    pub unweighed: BTreeMap<AgentId, Vec<Seq>>,
    /// `judge`
    pub stays: BTreeMap<AgentId, Stay>,
    /// Who knows whom from having heard them speak: the first knows the second.
    pub met: BTreeSet<(AgentId, AgentId)>,
    /// `judge`: when a pair, as `<a>+<b>`, last had an everyday encounter or a talk.
    pub chatted: BTreeMap<String, Ms>,
    /// `meet`: encounters with neither a chat nor an opening yet, with their instant.
    pub waiting: Vec<(Ms, Encounter)>,
    /// `meet`
    pub meeting: Option<Running>,
    /// `meet`: how the last exchange ended, for whoever keeps the voices.
    #[serde(skip)]
    pub ended: Option<Finished>,
    /// `plan`
    pub plans: BTreeMap<PlanId, Plan>,
    /// `bond`
    pub matters: BTreeMap<MatterId, Matter>,
    /// `known`
    pub known: BTreeMap<AgentId, Vec<Known>>,
    /// `known`: each character's day since they last woke.
    pub today: BTreeMap<AgentId, Today>,
    /// `known`: what each speaker, the outer key, told each other person in their last talks.
    pub told: BTreeMap<AgentId, BTreeMap<AgentId, Vec<Told>>>,
    /// `known`: every waking of each character so far.
    pub woke: BTreeMap<AgentId, Vec<Ms>>,
    /// `post`
    pub posts: BTreeMap<Seq, Post>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DayState {
    pub day: u32,
    pub awake: bool,
    /// The bedtime if awake, otherwise the next waking.
    pub until: Ms,
    /// Attempts not judged yet.
    pub tries: Vec<Attempt>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Stay {
    pub place: PlaceId,
    /// The attempt that brought them, for others to see. Absent when they are just at home.
    pub what: Option<String>,
    pub from: Ms,
    /// They stay on after this until something else starts.
    pub busy_until: Ms,
    /// Until then they are in a conversation, which nothing cuts short.
    pub talk_until: Ms,
    /// Until then they are on their way back from a trip they gave up, and nobody sees them.
    pub back_at: Ms,
    /// Where they are going and since when, once something happened on the way.
    pub heading: Option<(PlaceId, Ms)>,
    /// The plan whose step brought them here.
    pub plan: Option<PlanId>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Running {
    pub open: Open,
    pub turns: Vec<Turn>,
    /// The records of the turns.
    pub records: Vec<Seq>,
}

/// The end of a chat or a meeting.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub meeting: MeetingId,
    pub agents: Vec<AgentId>,
    pub record: Seq,
    pub what: Option<String>,
    /// Who spoke how to the other.
    pub spoke: Vec<(AgentId, String)>,
    /// What each took from it about themselves.
    pub took: Vec<(AgentId, String)>,
    /// They talked turn by turn and did not just pass each other.
    pub held: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    pub agents: Vec<AgentId>,
    /// Who put it forward, for one that came out of a talk with a guest. The guest comes and
    /// goes, so it holds no dated step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<AgentId>,
    /// As it was written. What anyone reads later is `told`.
    pub aim: String,
    /// When, unless it stood from the start.
    #[serde(skip)]
    pub written: Option<Ms>,
    pub next: Option<Next>,
    pub state: PlanState,
    /// Ticks in which a step of it happened as meant.
    pub kept: Vec<Seq>,
    /// Wakes since the last miss without a new date or an end.
    pub unanswered: Option<u32>,
    /// Why it ended, once it has.
    pub ended: Option<String>,
    /// Every record that made, moved, met, missed or ended it.
    pub trail: Vec<Seq>,
    /// World time of the last of them.
    pub changed: Ms,
    /// When the words of the next step were written, unless they are those of its own day.
    #[serde(skip)]
    pub worded: Option<Ms>,
    /// When the next step was set. Nobody sets out for it before that.
    #[serde(skip)]
    pub set: Ms,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanState {
    /// One of them put it forward and the other has not said yes. It binds nobody.
    Proposed,
    Open,
    /// The next step fell into a gap. Nobody broke it. It needs a new date.
    Held,
    Done,
    /// Missed, then unanswered for too long.
    Failed,
    /// Given up by the one whose plan it was.
    Dropped,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Matter {
    pub of: AgentId,
    pub toward: AgentId,
    pub text: String,
    pub opened: Seq,
    pub settled: Option<Seq>,
}

/// What bedtime looks back on. A gap empties it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Today {
    /// This character's own verdicts, with their ticks.
    pub ticks: Vec<(Seq, Verdict)>,
    /// The day's chats and meetings as this character knows them.
    pub meetings: Vec<Known>,
    /// What they said about their own life. Bedtime must not contradict it.
    pub told: Vec<String>,
}

/// What a character said of themselves and settled in one talk, in their own notes.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Told {
    pub at: Ms,
    pub told: Vec<String>,
}

/// One thing one character knows, and how.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Known {
    /// The record that taught it.
    pub seq: Seq,
    /// The record of what happened, the same for everyone who knows of it.
    pub event: Seq,
    pub how: How,
    pub occurred: Ms,
    pub learned: Ms,
    pub place: Option<PlaceId>,
    pub with: Vec<AgentId>,
    pub what: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    TookPart,
    /// A shared account of a conversation, distinct from simply being at the same place.
    Met,
    /// A private bedtime summary, distinct from an account of one event.
    Summary,
    Saw,
    Heard {
        from: AgentId,
        about: Seq,
    },
    Read {
        author: String,
    },
    /// By someone outside, to this character.
    Told {
        by: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Post {
    pub author: String,
    pub text: String,
    pub at: Ms,
    /// Set for the person's posts.
    pub source: Option<(String, u64)>,
    pub comments: Vec<(AgentId, Ms, String)>,
    pub read_by: BTreeSet<AgentId>,
}

// ---- The next step ----

/// Chosen from `Life` and the time alone. Its key is the same after a restart.
#[derive(Clone, Debug, PartialEq)]
pub enum Due {
    Wake {
        agent: AgentId,
        day: u32,
        at: Ms,
    },
    Rethink {
        agent: AgentId,
        day: u32,
        at: Ms,
        about: Vec<Seq>,
    },
    Tick {
        at: Ms,
    },
    Chat {
        at: Ms,
        encounter: Encounter,
    },
    Open {
        at: Ms,
        encounter: Encounter,
    },
    Turn {
        meeting: MeetingId,
        n: u32,
        agent: AgentId,
    },
    Close {
        meeting: MeetingId,
    },
    Sleep {
        agent: AgentId,
        day: u32,
        at: Ms,
    },
    /// A guest calls on someone.
    Visit {
        at: Ms,
        encounter: Encounter,
    },
    /// Nothing more is due up to here.
    Reach {
        at: Ms,
    },
    Outside(Outside),
    Gap {
        from: Ms,
        to: Ms,
    },
}

pub fn meeting_id(at: Ms, encounter: &Encounter) -> MeetingId {
    let [a, b] = &encounter.agents;
    format!("meet/{at}/{a}+{b}")
}

impl Due {
    pub fn key(&self) -> String {
        match self {
            Self::Wake { agent, day, .. } => format!("life/{agent}/{day}/wake"),
            Self::Sleep { agent, day, .. } => format!("life/{agent}/{day}/sleep"),
            Self::Rethink {
                agent, day, about, ..
            } => {
                let last = about.last().copied().unwrap_or_default();
                format!("life/{agent}/{day}/again/{last}")
            }
            Self::Tick { at } => format!("tick/{at}"),
            Self::Reach { at } => format!("reach/{at}"),
            Self::Visit { at, encounter } => {
                format!("visit/{at}/{}", encounter.agents.join("+"))
            }
            Self::Chat { at, encounter } => format!("{}/chat", meeting_id(*at, encounter)),
            Self::Open { at, encounter } => format!("{}/open", meeting_id(*at, encounter)),
            Self::Turn { meeting, n, .. } => format!("{meeting}/{n}"),
            Self::Close { meeting } => format!("{meeting}/close"),
            Self::Outside(Outside::Words { source, .. }) => {
                format!("in/{}@{}", source.id, source.revision)
            }
            Self::Outside(Outside::Talked { agent, source, .. }) => {
                format!("talked/{agent}/{}@{}", source.id, source.revision)
            }
            Self::Gap { from, to } => format!("gap/{from}/{to}"),
        }
    }
}
