// SPDX-License-Identifier: AGPL-3.0-only
//! Restartable World progression. Only the host can claim and accept the proposals.
pub(crate) mod draft;
mod history;
pub(crate) mod memory;
mod request;
#[cfg(test)]
pub(crate) mod tests;
use crate::{
    Activity, Due, Memories, Phase, Schedule, Slot,
    context::{Brought, Keepsakes},
    schedule::{self, Past},
    stream::Stream,
    voices::{Voice, Voices, Voicing},
};
use draft::{Beat, Entry, Exchange, parse};
use psys_outlets::{At, BoxFuture, Json, Owner, commit::*, run::*};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

pub struct World {
    schedule: Schedule,
    seat: Arc<dyn Commit>,
    stream: Stream<Past>,
    profile: CallProfile,
    meetings: Option<CallProfile>,
    memories: Keepsakes,
    voices: Voicing,
    // Advisory only. The seat owns the retry budget across restarts.
    copied: Mutex<Option<StepKey>>,
    shortened: Mutex<Option<(Step, Arc<Value>)>>,
    extract: fn(&Step, Material<'_>) -> Result<Proposal, WorkerError>,
}

fn ready(step: Step, at: At, kind: &str, body: Value) -> Todo {
    let p = Proposal {
        kind: kind.into(),
        at,
        body: Json(body.to_string()),
        made_from: vec![],
    };
    Todo::Ready(step, vec![p])
}

impl World {
    pub fn new(schedule: Schedule, seat: Arc<dyn Commit>, model: String) -> Self {
        Self {
            stream: Stream::new("world".into(), schedule.owner.clone(), Past::default()),
            schedule,
            seat,
            profile: CallProfile::new(model, "low"),
            extract: draw,
            shortened: Mutex::new(None),
            meetings: None,
            memories: Keepsakes::default(),
            voices: Voicing::default(),
            copied: Mutex::new(None),
        }
    }
    /// Replace the model, thinking and output limit of every step.
    #[must_use]
    pub fn with_profile(mut self, profile: CallProfile) -> Self {
        self.profile = profile;
        self
    }
    /// Asks for meetings with these settings as [`CallKind::WorldMeeting`]. Days keep the others.
    #[must_use]
    pub fn with_meetings(mut self, profile: CallProfile) -> Self {
        self.meetings = Some(profile);
        self
    }
    #[must_use]
    pub fn with_memories(mut self, memories: Arc<dyn Memories>) -> Self {
        self.memories = Keepsakes::from(memories);
        self
    }
    /// Who the people here are. Without it they have only their names.
    #[must_use]
    pub fn with_voices(mut self, voices: Arc<dyn Voices>) -> Self {
        self.voices = Voicing::from(voices);
        self
    }

    async fn remember(&self, step: &mut Step, brought: Vec<Brought>) -> Result<Value, WorkerError> {
        let mut notes = Vec::new();
        for (agent, note) in brought {
            if note.sources.iter().any(|s| step.basis.contains(s)) {
                continue;
            }
            if self
                .seat
                .fallen(&note.sources)
                .await
                .map_err(|e| WorkerError(e.0))?
                .is_empty()
            {
                let mut item = json!({"agent_id":agent,"detail":note.detail});
                // Reading the answer takes these off the end of the basis again.
                if note.sources.len() > 1 {
                    item["sources"] = json!(note.sources.len());
                }
                notes.push(item);
                step.basis.extend(note.sources);
            }
        }
        Ok(Value::Array(notes))
    }

    async fn prepare(&self, due: Due<'_>, records: &[Record]) -> Result<Todo, WorkerError> {
        let Due {
            mut step,
            slot,
            gap,
        } = due;
        if let Some((agent, end)) = gap {
            return Ok(ready(
                step,
                slot.at,
                "world_gap",
                json!({"agent_id":agent,"from":slot.at.0,"to":end.0}),
            ));
        }
        let item = &self.schedule.activities[slot.activity];
        let (mut input, basis) = request::input(slot, item, records, self.seat.as_ref()).await?;
        let required = match item {
            Activity::Journal(day) => &day.basis,
            Activity::Meet(_) => &basis,
        };
        if !required.is_empty()
            && !self
                .seat
                .fallen(required)
                .await
                .map_err(|e| WorkerError(e.0))?
                .is_empty()
        {
            return Ok(ready(
                step,
                slot.at,
                "world_skipped",
                json!({"reason":"withdrawn"}),
            ));
        }
        step.basis = basis;
        if let Activity::Meet(m) = item
            && slot.phase == Phase::Open
        {
            let kind = if m.possible() && !self.schedule.occupied(m, records) {
                "world_open"
            } else {
                "world_absent"
            };
            input["participants"] = json!(m.ids());
            return Ok(ready(step, slot.at, kind, input));
        }
        let scene = schedule::scene(slot, item);
        // Looked at again for every step. They stay out of the basis, because an event here is
        // made from all of its basis and has to outlast how somebody once spoke.
        let voices = self.voices.begin(&scene, self.seat.as_ref()).await?;
        introduce(&mut input, &voices);
        let brought = self.memories.bring(&step.owner, &scene, slot.at).await?;
        input["remembers"] = self.remember(&mut step, brought).await?;
        if self
            .copied
            .lock()
            .is_ok_and(|key| key.as_ref() == Some(&step.key))
        {
            input["retry"] = json!(memory::REASON);
        }
        let mut run = request::ask(&step, slot, &self.profile, input)?;
        if let (Some(profile), Activity::Meet(_)) = (&self.meetings, item) {
            crate::patience::meeting(&mut run, profile);
        }
        Ok(Todo::Ask(step, Runs::one(run)))
    }
}

impl Worker for World {
    fn name(&self) -> &str {
        "world"
    }
    fn next<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<Todo>, WorkerError>> {
        Box::pin(async move {
            if owner != &self.schedule.owner {
                return Err(WorkerError("wrong world owner".into()));
            }
            let seen = self.stream.read(self.seat.as_ref()).await?;
            let records = &seen.state.records;
            let due = self.schedule.due(&seen, now)?;
            if let Some(ended) = Schedule::last_ended(records)? {
                self.voices.end(&ended).await?;
            }
            match due {
                Some(due) => self.prepare(due, records).await.map(Some),
                None => Ok(None),
            }
        })
    }
    fn wake_at<'a>(
        &'a self,
        owner: &'a Owner,
        now: At,
    ) -> BoxFuture<'a, Result<Option<At>, WorkerError>> {
        Box::pin(async move {
            if owner != &self.schedule.owner {
                return Err(WorkerError("wrong world owner".into()));
            }
            // Slots are in time order.
            Ok(self
                .schedule
                .slots
                .iter()
                .map(|s| s.at)
                .find(|at| *at > now))
        })
    }
    fn read(&self, step: &Step, asked: &[Asked<'_>]) -> Result<Vec<Proposal>, WorkerError> {
        let slot = self
            .schedule
            .slots
            .iter()
            .find(|s| s.key == step.key.0)
            .ok_or_else(|| WorkerError("unknown world step".into()))?;
        if step.owner != self.schedule.owner || step.engine != self.name() {
            return Err(WorkerError("mismatched world request".into()));
        }
        let result = (self.extract)(
            step,
            Material {
                slot,
                activity: &self.schedule.activities[slot.activity],
                asked,
                shortened: &self.shortened,
            },
        );
        if let Err(error) = &result
            && error.0 == memory::REASON
            && let Ok(mut key) = self.copied.lock()
        {
            *key = Some(step.key.clone());
        }
        Ok(vec![result?])
    }
    fn shorter(&self, step: &Step, asked: &Private) -> Option<Private> {
        let mut input: Value = serde_json::from_str(&asked.input).ok()?;
        // Asked contains only what was sent. Keep one original meeting locally
        // so pruning the prompt cannot prune the copy check.
        let original = (input.get("history").is_some() && input.get("shortened").is_none())
            .then(|| json!({"history":input["history"],"observations":input["observations"]}));
        let mut reduced = false;
        if let Some(history) = input.get_mut("history").and_then(Value::as_array_mut) {
            for participant in history {
                let events = participant["events"].as_array_mut()?;
                if !events.is_empty() {
                    events.drain(..events.len().div_ceil(2));
                    reduced = true;
                }
            }
        }
        if !reduced {
            // The latest beat anchors the next action or close. Day entries
            // can still be written without any observations.
            let meeting = input.get("participants").is_some();
            let observations = input["observations"].as_array_mut()?;
            if observations.len() <= usize::from(meeting) {
                return None;
            }
            observations.drain(..observations.len().div_ceil(2));
        }
        if let Some(original) = original {
            *self.shortened.lock().ok()? = Some((step.clone(), Arc::new(original)));
            input["shortened"] = json!(true);
        }
        Some(Private {
            input: input.to_string(),
            ..asked.clone()
        })
    }
    fn give_up(&self, step: &Step) -> Vec<Proposal> {
        let at = self
            .schedule
            .slots
            .iter()
            .find(|s| s.key == step.key.0)
            .map_or(At(0), |s| s.at);
        vec![Proposal {
            kind: "world_give_up".into(),
            at,
            body: Json("{}".into()),
            made_from: vec![],
        }]
    }
}

/// Adds to each person in a request how they are in this scene.
fn introduce(input: &mut Value, voices: &[Voice]) {
    let person = |person: &mut Value| {
        let id = person["agent_id"].as_str();
        if let Some(voice) = voices.iter().find(|v| Some(v.agent.as_str()) == id) {
            person["perspective"] = json!(voice.perspective);
            person["tone"] = json!(voice.tone);
            person["toward"] = voice
                .toward
                .iter()
                .map(|(to, how)| json!({"agent_id":to,"closeness":how.closeness,"spoke":how.spoke}))
                .collect();
        }
    };
    if let Some(people) = input.get_mut("participants").and_then(Value::as_array_mut) {
        people.iter_mut().for_each(person);
    } else if let Some(agent) = input.get_mut("agent") {
        person(agent);
    }
}

struct Material<'a> {
    slot: &'a Slot,
    activity: &'a Activity,
    asked: &'a [Asked<'a>],
    shortened: &'a Mutex<Option<(Step, Arc<Value>)>>,
}

fn cast(activity: &Activity) -> Vec<&str> {
    match activity {
        Activity::Meet(m) => m.ids().to_vec(),
        Activity::Journal(d) => vec![d.agent.agent_id.as_str()],
    }
}

fn draw(step: &Step, material: Material<'_>) -> Result<Proposal, WorkerError> {
    let Material {
        slot,
        activity,
        asked,
        shortened,
    } = material;
    let [Asked { run, answer }] = asked else {
        return Err(WorkerError("expected one answer".into()));
    };
    let input: Value = parse(&run.input)?;
    if run.owner != step.owner || input["step"] != slot.key {
        return Err(WorkerError("mismatched world input".into()));
    }
    let (kind, mut body) = match (activity, slot.phase) {
        (Activity::Meet(_), Phase::Beat) => ("world_event", json!(Beat::checked(&answer.0)?)),
        (Activity::Meet(m), Phase::Views) => {
            let views = Exchange::checked(&answer.0, m.ids())?;
            if !views.complete() {
                return Err(WorkerError("both directions required".into()));
            }
            ("world_views", json!(views))
        }
        (Activity::Journal(_), Phase::Entry | Phase::Summary) => {
            let allowed = input["observations"]
                .as_array()
                .ok_or_else(|| WorkerError("missing observations".into()))?
                .iter()
                .filter_map(|o| o["event_ref"].as_str().map(str::to_owned))
                .collect();
            let kind = if slot.phase == Phase::Entry {
                "world_day"
            } else {
                "world_day_close"
            };
            (kind, json!(Entry::checked(&answer.0, &allowed)?))
        }
        _ => return Err(WorkerError("unexpected model answer".into())),
    };
    let witnesses = cast(activity);
    draft::check_post(&mut body["post"], &witnesses, slot.at.0)?;
    let memories = input["remembers"]
        .as_array()
        .ok_or_else(|| WorkerError("missing memory slot".into()))?;
    let rests = memories.iter().map(|m| m["sources"].as_u64().unwrap_or(1));
    let durable = usize::try_from(rests.sum::<u64>())
        .ok()
        .and_then(|sources| step.basis.len().checked_sub(sources))
        .ok_or_else(|| WorkerError("invalid memory sources".into()))?;
    let notes: Vec<_> = memories
        .iter()
        .filter_map(|m| m["detail"].as_str())
        .flat_map(str::lines)
        .collect();
    if memory::copied(&body, &notes, &[]) {
        return Err(WorkerError(memory::REASON.into()));
    }
    if let Activity::Meet(meeting) = activity {
        let original;
        let context = if input["shortened"] == true {
            original = shortened
                .lock()
                .ok()
                .and_then(|entry| {
                    entry
                        .as_ref()
                        .filter(|(s, _)| s == step)
                        .map(|(_, v)| Arc::clone(v))
                })
                .ok_or_else(|| WorkerError("missing original meeting history".into()))?;
            original.as_ref()
        } else {
            &input
        };
        if history::copied(&body, context, meeting)? {
            return Err(WorkerError(memory::REASON.into()));
        }
    }
    body["witnesses"] = json!(witnesses);
    body["occurred_at"] = json!(slot.at.0);
    body["learned_at"] = json!(slot.at.0);
    body["event_key"] = json!(slot.key);
    let made_from: Vec<_> = step.basis[..durable]
        .iter()
        .filter(|source| history::is_record(source))
        .cloned()
        .collect();
    if let Some(citations) = body.get_mut("made_from").and_then(Value::as_array_mut) {
        citations.retain(|citation| {
            made_from
                .iter()
                .any(|s| citation == &format!("{}@{}", s.id, s.revision))
        });
    }
    Ok(Proposal {
        kind: kind.into(),
        at: slot.at,
        body: Json(body.to_string()),
        made_from,
    })
}
