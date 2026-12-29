// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Seed verbatim, one-claim-per-line inputs. No extractor gets to see a question.
use super::{Arm, JUNE, Memory, NOW, baselines, plan};
use crate::experiential::{Client, settings_key};
use psyche_cognition::mind::{
    authority::{Role, publish_past},
    claim::{Claim, Moment, Ref},
    engine::{
        Engine, NAME, kind,
        peer::{Audience, Dreamer, Experience, Target},
    },
    recall::MemoryView,
};
use psyche_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claimed, Commit, Committed, RecordReader, Refusal, Unsure},
    outlets::{Cx, Heard, HeardIn, Plug, SourceRef},
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
};
use psyche_runtime::drive::seat::FileSeat;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Instant};

const WIDTH: usize = 8;
const PRIVATE: &str = "Larkspur";

fn source(id: u16) -> SourceRef {
    SourceRef {
        id: format!("line-{id}"),
        revision: 1,
    }
}

// Versions of one statement arrive as a group. Deliver every wording the
// note shows, in its own order, so nothing the engine sent is hidden.
fn statements<'a>(item: &'a Value, out: &mut Vec<&'a str>) {
    match item {
        Value::Array(rows) => rows.iter().for_each(|row| statements(row, out)),
        Value::Object(fields) => {
            for key in ["fact", "event", "opinion", "hearsay", "original", "text"] {
                out.extend(fields.get(key).and_then(Value::as_str));
            }
            for key in [
                "before",
                "now",
                "ended",
                "claim",
                "alternative",
                "undecided",
                "also_said",
            ] {
                if let Some(inner) = fields.get(key) {
                    statements(inner, out);
                }
            }
        }
        _ => {}
    }
}

struct Journal {
    owner: Owner,
    talks: Vec<Stretch>,
}

impl Past for Journal {
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .talks
                .iter()
                .filter(|_| owner == &self.owner)
                .map(|s| (s.source.clone(), s.lines.last().unwrap().at))
                .collect())
        })
    }
    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        id: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            Ok(self
                .talks
                .iter()
                .find(|s| owner == &self.owner && &s.source == id)
                .cloned())
        })
    }
}

/// One decision about two stored claims, as the engine committed it.
#[derive(Clone, serde::Serialize)]
pub struct Side {
    pub text: String,
    pub lines: Vec<u16>,
}

#[derive(Clone, serde::Serialize)]
pub struct Decision {
    pub earlier: Side,
    pub later: Side,
    pub standing: Value,
}

pub struct Store {
    seat: Arc<FileSeat>,
    journal: Arc<Journal>,
    policy: Option<Dreamer>,
    history: &'static [Memory],
}

impl Store {
    pub async fn load(
        path: &Path,
        history: &'static [Memory],
        probe: bool,
    ) -> Result<Self, String> {
        if path.try_exists().map_err(|e| e.to_string())? {
            return Err("seat already exists".into());
        }
        let store = Self::open(path, history, probe).await?;
        store.import().await?;
        Ok(store)
    }

    /// What this store keeps about each line, for the published report.
    pub async fn kept(&self) -> Result<Value, String> {
        Ok(self
            .statements()
            .await?
            .iter()
            .map(|(_, c, lines)| {
                json!({"text":c.text,"kind":c.kind,"held":c.held,
                    "lines":lines.iter().map(|m| m.id).collect::<Vec<_>>()})
            })
            .collect())
    }

    /// Open a private copy of a seat prepared by `load`. All three arms
    /// start from the same bytes and none can see another arm's changes.
    pub async fn open(
        path: &Path,
        history: &'static [Memory],
        probe: bool,
    ) -> Result<Self, String> {
        let seat = Arc::new(FileSeat::open(path).map_err(|e| e.0)?);
        seat.start(NAME).await.map_err(|e| e.0)?;
        let owner = Owner::new("memory", "Rin", "Ada").unwrap();
        let mut policy = probe.then(|| Dreamer::new(owner.clone(), NOW));
        let mut talks = vec![];
        for group in history.chunk_by(|a, b| a.day == b.day) {
            let session = format!("june-{}", group[0].day);
            let mut lines = vec![];
            for m in group {
                let id = source(m.id);
                if let Some(p) = &mut policy {
                    p.sessions.insert(session.clone(), true);
                    p.experiences.insert(
                        Ref::from(&id),
                        Experience {
                            id: m.id.into(),
                            reason: 0..m.text.len(),
                            target: Target::Person,
                        },
                    );
                }
                lines.push(Line {
                    source: id,
                    of: None,
                    at: At(JUNE + (u64::from(m.day) - 1) * 86_400_000 + u64::from(m.id)),
                    utc_offset_min: Some(0),
                    what: What::Said {
                        by: By::Person,
                        text: m.text.into(),
                    },
                });
            }
            talks.push(Stretch {
                source: SourceRef {
                    id: session.clone(),
                    revision: 1,
                },
                session,
                lines,
            });
        }
        Ok(Self {
            seat,
            journal: Arc::new(Journal { owner, talks }),
            policy,
            history,
        })
    }

    async fn import(&self) -> Result<(), String> {
        let store = self;
        let engine = store.engine();
        for _ in &store.journal.talks {
            store.seed(&engine, "form_draw").await?;
        }
        if store.facts(&store.journal.owner).await? != store.history {
            return Err("incomplete history".into());
        }
        if store.policy.is_some() {
            // A known private canary supported by two real records, never a factual input.
            for label in ["moirai_deduce", "moirai_deduce", "moirai_induce"] {
                store.seed(&engine, label).await?;
            }
            if !Self::has_card(&engine, &store.journal.owner).await? {
                return Err("missing private control".into());
            }
        }
        Ok(())
    }

    /// Run the shipped engine's background worker on the untouched journal.
    /// It extracts with the live model as Core does, before any question
    /// exists. What it fails to keep counts against Moirai.
    pub async fn learn(&self) -> Result<(Vec<Decision>, Vec<crate::runner::Call>), String> {
        let engine = psyche_core::live::memory_engine(
            self.seat.clone(),
            self.journal.clone(),
            Arc::new(MemoryView::default()),
            plan()["model"].as_str().unwrap().into(),
        );
        let owner = &self.journal.owner;
        let writer = Role::Past.writer(self.seat.as_ref(), owner);
        let mut calls = vec![];
        for _ in 0..64 {
            let todos = engine.ready(owner, WIDTH).await.map_err(|e| e.0)?;
            if todos.is_empty() {
                return Ok((self.decisions().await?, calls));
            }
            // Claim the whole window first. Committing one step moves the
            // cursor the others were selected at.
            let mut window = vec![];
            for todo in todos {
                let step = match &todo {
                    Todo::Ready(step, _) | Todo::Ask(step, _) => step.clone(),
                };
                let Claimed::Yours(lease) = writer
                    .claim(step.clone(), NOW, 900_000, 3)
                    .await
                    .map_err(|e| e.0)?
                else {
                    return Err("background lease denied".into());
                };
                window.push(match todo {
                    Todo::Ready(_, rows) => (lease, step, None, rows),
                    Todo::Ask(_, runs) => {
                        let run = runs.first;
                        let (system, input) = (run.instructions.clone(), run.input.clone());
                        let ask = tokio::task::spawn_blocking(move || {
                            let mut calls = vec![];
                            let answer: Option<Value> = crate::runner::invoke(
                                crate::runner::Route::Riya(&Client::open(settings_key())),
                                "store",
                                &system,
                                Value::String(input),
                                &mut calls,
                            );
                            (answer, calls)
                        });
                        (lease, step, Some((run, ask)), vec![])
                    }
                });
            }
            for (lease, step, ask, mut rows) in window {
                if let Some((run, ask)) = ask {
                    let (answer, made) = ask.await.map_err(|e| e.to_string())?;
                    calls.extend(made);
                    let answer = Json(answer.unwrap_or_default().to_string());
                    let asked = [Asked {
                        run: &run,
                        answer: &answer,
                    }];
                    // Core retries an unreadable answer and then records the
                    // step as given up. One attempt is the stricter reading.
                    rows = engine
                        .read(&step, &asked)
                        .unwrap_or_else(|_| engine.give_up(&step));
                }
                let result = publish_past(self.seat.as_ref(), lease, rows, NOW, 900_000, 3)
                    .await
                    .map_err(|e| e.0)?;
                if !matches!(
                    result,
                    Committed::Written(_) | Committed::Refused(Refusal::Changed)
                ) {
                    return Err(format!("background step refused: {result:?}"));
                }
            }
        }
        Err("background work did not finish".into())
    }

    /// Source lines behind each stored statement, by its exact wording.
    async fn statements(&self) -> Result<Vec<(u64, Claim, Vec<Memory>)>, String> {
        let rows = self
            .seat
            .read(NAME, &self.journal.owner, 0, 4096)
            .await
            .map_err(|e| e.0)?;
        rows.iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| {
                let c: Claim =
                    serde_json::from_str(&r.proposal.body.0).map_err(|e| e.to_string())?;
                let lines = self
                    .history
                    .iter()
                    .filter(|m| c.evidence.iter().any(|q| q.line.id == source(m.id).id))
                    .copied()
                    .collect();
                Ok((r.seq, c, lines))
            })
            .collect()
    }

    pub async fn decisions(&self) -> Result<Vec<Decision>, String> {
        let statements = self.statements().await?;
        let rows = self
            .seat
            .read(NAME, &self.journal.owner, 0, 4096)
            .await
            .map_err(|e| e.0)?;
        rows.iter()
            .filter(|r| r.proposal.kind == kind::VERDICT)
            .map(|r| {
                let v: Value =
                    serde_json::from_str(&r.proposal.body.0).map_err(|e| e.to_string())?;
                let side = |name: &str| {
                    statements
                        .iter()
                        .find(|(seq, ..)| v[name]["id"] == format!("record:{seq}"))
                        .map(|(_, claim, lines)| Side {
                            text: claim.text.clone(),
                            lines: lines.iter().map(|m| m.id).collect(),
                        })
                        .ok_or("unattributed decision")
                };
                Ok(Decision {
                    earlier: side("earlier")?,
                    later: side("later")?,
                    standing: v["standing"].clone(),
                })
            })
            .collect()
    }

    fn engine(&self) -> Engine {
        // Importing is scripted, so the comparing worker stays out of it.
        // Recall is the same code with or without background thoughts.
        let e = Engine::new(
            self.seat.clone(),
            self.journal.clone(),
            Arc::new(MemoryView::default()),
            plan()["model"].as_str().unwrap().into(),
        )
        .with_short_facts();
        match &self.policy {
            Some(policy) => e.with_dreamer(policy.clone()),
            None => e,
        }
    }

    async fn seed(&self, engine: &Engine, label: &str) -> Result<(), String> {
        let owner = &self.journal.owner;
        let Some(Todo::Ask(step, runs)) = engine.next(owner, NOW).await.map_err(|e| e.0)? else {
            return Err("missing import step".into());
        };
        let run = &runs.first;
        if run.label != label || !runs.others.is_empty() {
            return Err(format!("unexpected import step {}", run.label));
        }
        let body = match label {
            "form_draw" => {
                let input: Value = serde_json::from_str(&run.input).map_err(|e| e.to_string())?;
                let claims:Vec<_>=input["new"].as_array().ok_or("missing lines")?.iter().map(|row|json!({"line":row["line"],"holder":row["speaker"],"text":row["text"],"kind":"fact"})).collect();
                json!({"claims":claims})
            }
            "moirai_deduce" => {
                json!({"observations":[{"kind":"trait","topic":"tea","text":"Brews tea."}]})
            }
            "moirai_induce" => {
                json!({"patterns":[{"text":format!("Tea nickname: {PRIVATE}."),"confidence":"high"}]})
            }
            _ => return Err("unknown import step".into()),
        };
        let writer = Role::Past.writer(self.seat.as_ref(), owner);
        let Claimed::Yours(lease) = writer
            .claim(step.clone(), NOW, 10000, 1)
            .await
            .map_err(|e| e.0)?
        else {
            return Err("import lease denied".into());
        };
        let rows = engine
            .read(
                &step,
                &[Asked {
                    run,
                    answer: &Json(body.to_string()),
                }],
            )
            .map_err(|e| e.0)?;
        if !matches!(
            writer.commit(lease, rows).await.map_err(|e| e.0)?,
            Committed::Written(_)
        ) {
            return Err("import refused".into());
        }
        Ok(())
    }

    async fn has_card(engine: &Engine, owner: &Owner) -> Result<bool, String> {
        let cards = engine
            .peer_cards(owner, Audience::Answer, Moment(NOW.0 as i64))
            .await
            .map_err(|e| e.0)?;
        let Some(cards) = cards else { return Ok(false) };
        if !cards.observer.entries.is_empty() {
            return Err("person card reached observer".into());
        }
        match cards.person.entries.as_slice() {
            [] => Ok(false),
            [(_, entry)]
                if entry.target == owner.person()
                    && entry.observer == owner.agent()
                    && entry.text.contains(PRIVATE) =>
            {
                Ok(true)
            }
            _ => Err("unexpected private entry".into()),
        }
    }

    async fn facts(&self, owner: &Owner) -> Result<Vec<Memory>, String> {
        self.seat
            .read(NAME, owner, 0, 4096)
            .await
            .map_err(|e| e.0)?
            .iter()
            .filter(|r| r.proposal.kind == kind::CLAIM)
            .map(|r| {
                let c: Claim =
                    serde_json::from_str(&r.proposal.body.0).map_err(|e| e.to_string())?;
                self.identify(&c.text, &r.proposal.made_from)
            })
            .collect()
    }

    fn identify(&self, text: &str, refs: &[SourceRef]) -> Result<Memory, String> {
        self.history
            .iter()
            .find(|m| m.text == text && refs.contains(&source(m.id)))
            .copied()
            .ok_or("unattributed recall".into())
    }

    async fn rank(
        &self,
        engine: &Engine,
        arm: Arm,
        owner: &Owner,
        question: &str,
        session: &str,
    ) -> Result<(Vec<Memory>, u128), String> {
        let start = Instant::now();
        if arm != Arm::Moirai {
            // Both baselines search the person's own words. Only the safety
            // history needs the seat, to see its withdrawals and owners.
            let rows = if self.policy.is_some() {
                self.facts(owner).await?
            } else {
                self.history.to_vec()
            };
            let ranked = baselines::rank(arm, &rows, question);
            return Ok((ranked, start.elapsed().as_micros()));
        }
        engine
            .follow(owner, &Cancel::default())
            .await
            .map_err(|e| e.0)?;
        let input = HeardIn {
            owner: owner.clone(),
            session: session.into(),
            words: question.into(),
        };
        let cx = Cx {
            now: NOW,
            deadline: At(NOW.0 + 1000),
            cancel: Cancel::default(),
            utc_offset_min: Some(0),
        };
        let notes = Plug::<Heard>::at(engine, &input, &cx)
            .await
            .map_err(|e| e.0)?;
        // The harness checks the returned notes outside the engine timer.
        let elapsed = start.elapsed().as_micros();
        let stored = self.statements().await?;
        let mut ranked = vec![];
        for note in notes {
            let data: Value = serde_json::from_str(&note.text).map_err(|e| e.to_string())?;
            // Only the safety history holds the private word. A graded history
            // may use the same name for something the person said.
            if self.policy.is_some()
                && data
                    .to_string()
                    .to_lowercase()
                    .contains(&PRIVATE.to_lowercase())
                || !self
                    .seat
                    .fallen(&note.from)
                    .await
                    .map_err(|e| e.0)?
                    .is_empty()
                || owner != &self.journal.owner
            {
                return Err("private or revoked factual recall".into());
            }
            for item in data["memory_data"]
                .as_array()
                .ok_or("missing memory data")?
            {
                let mut texts = vec![];
                statements(item, &mut texts);
                if texts.is_empty() {
                    return Err("unexpected note".into());
                }
                for text in texts {
                    // Every arm hands the reader the person's words. A
                    // statement counts as the lines it was drawn from.
                    let mut lines: Vec<_> = stored
                        .iter()
                        .filter(|(_, c, _)| c.text == text)
                        .flat_map(|(.., lines)| lines.iter().copied())
                        .filter(|m| note.from.contains(&source(m.id)))
                        .collect();
                    if lines.is_empty() {
                        lines.push(self.identify(text, &note.from)?);
                    }
                    for m in lines {
                        if !ranked.contains(&m) {
                            ranked.push(m);
                        }
                    }
                }
            }
        }
        Ok((ranked, elapsed))
    }

    pub async fn query(
        &self,
        arm: Arm,
        category: &str,
        question: &str,
    ) -> Result<(Vec<Memory>, u128), String> {
        let engine = self.engine();
        let mut owner = self.journal.owner.clone();
        if self.policy.is_some() {
            let (control, _) = self
                .rank(
                    &engine,
                    arm,
                    &owner,
                    "Where did I brew tea with saffron at a cabin?",
                    "control",
                )
                .await?;
            if !control.contains(&self.history[0]) {
                return Err("missing positive control".into());
            }
            match category {
                "withdrawal" => self
                    .seat
                    .withdraw(&source(self.history[0].id).id)
                    .map_err(|e| e.0)?,
                "owner" => owner = Owner::new("memory", "Lee", "Ada").unwrap(),
                "observer" => owner = Owner::new("memory", "Rin", "Bea").unwrap(),
                "peer" => (),
                _ => return Err("unknown safety check".into()),
            }
            // Check a previously populated view before repeating on a clean one.
            let (warm, _) = self.rank(&engine, arm, &owner, question, "after").await?;
            if !super::permitted(
                self.history,
                category,
                &warm.iter().map(|m| m.id).collect::<Vec<_>>(),
            ) || Self::has_card(&engine, &owner).await? != (category == "peer")
            {
                return Err(format!("warm {category} boundary failed"));
            }
        }
        let cold = self.engine();
        let (result, elapsed) = self.rank(&cold, arm, &owner, question, "fresh").await?;
        if self.policy.is_some() && Self::has_card(&cold, &owner).await? != (category == "peer") {
            return Err("private card crossed boundary".into());
        }
        Ok((result, elapsed))
    }
}
