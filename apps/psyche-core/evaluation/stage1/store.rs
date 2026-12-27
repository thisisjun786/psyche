// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Seed verbatim, one-claim-per-line inputs. No extractor gets to see a question.
use super::{Arm, Memory, baselines, plan};
use psyche_cognition::mind::{
    authority::Role,
    claim::{Claim, Moment, Ref},
    engine::{
        Engine, NAME, kind,
        peer::{Audience, Dreamer, Experience, Target},
    },
    recall::MemoryView,
};
use psyche_outlets::{
    At, BoxFuture, Cancel, Json, Owner,
    commit::{Claimed, Commit, Committed, Unsure},
    outlets::{Cx, Heard, HeardIn, Plug, SourceRef},
    past::{By, Line, Past, Stretch, What},
    run::{Asked, Todo, Worker},
};
use psyche_runtime::drive::seat::FileSeat;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Instant};

const JUNE: u64 = 1_748_736_000_000;
const NOW: At = At(JUNE + 28 * 86_400_000);
const PRIVATE: &str = "Larkspur";

fn source(id: u8) -> SourceRef {
    SourceRef {
        id: format!("line-{id}"),
        revision: 1,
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
        let store = Self {
            seat,
            journal: Arc::new(Journal { owner, talks }),
            policy,
            history,
        };
        let engine = store.engine();
        for _ in &store.journal.talks {
            store.seed(&engine, "form_draw").await?;
        }
        if store.facts(&store.journal.owner).await? != history {
            return Err("incomplete history".into());
        }
        if probe {
            // A known private canary supported by two real records, never a factual input.
            for label in ["moirai_deduce", "moirai_deduce", "moirai_induce"] {
                store.seed(&engine, label).await?;
            }
            if !Self::has_card(&engine, &store.journal.owner).await? {
                return Err("missing private control".into());
            }
        }
        Ok(store)
    }

    fn engine(&self) -> Engine {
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
                let claims:Vec<_>=input["new"].as_array().ok_or("missing lines")?.iter().map(|row|json!({"line":row["line"],"holder":row["speaker"],"text":row["text"],"quote":row["text"],"kind":"fact"})).collect();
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
            .read(NAME, owner, 0, 256)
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
            let ranked = baselines::rank(arm, &self.facts(owner).await?, question);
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
        let mut ranked = vec![];
        for note in notes {
            let data: Value = serde_json::from_str(&note.text).map_err(|e| e.to_string())?;
            if data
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
                let text = item["fact"]
                    .as_str()
                    .or_else(|| item["original"].as_str())
                    .ok_or("unexpected note")?;
                let m = self.identify(text, &note.from)?;
                if !ranked.contains(&m) {
                    ranked.push(m);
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
            if !super::permitted(category, &warm.iter().map(|m| m.id).collect::<Vec<_>>())
                || Self::has_card(&engine, &owner).await? != (category == "peer")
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
