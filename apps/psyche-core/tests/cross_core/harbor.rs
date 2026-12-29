// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Harbor's own core. It serves one message and exits, like a small product would.
//! It knows the product contract and the public engine APIs, and nothing of Psyche Core.
use psyche_cognition::moirai::{FactPlace, Recall, Remember};
use psyche_contract::Contract;
use psyche_model::{Clock, Gateway};
use psyche_outlets::{
    outlets::Plugs,
    past::{By, Line, Past, What},
    store::StoreError,
};
use psyche_permission::{Gate, Rules};
use psyche_record::Sessions;
use psyche_runtime::{
    EventKind, How, Icarus, Parts, drive::seat::FileSeat, host::dispatch::Dispatcher,
};
use psyche_tools::{Hands, catalog};
use psyche_types::{At, Call, Delivery, Entry, Item, Kind, Owner, SessionKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc, time::SystemTime};

#[derive(Serialize, Deserialize)]
pub struct Job {
    pub product: PathBuf,
    pub agent: String,
    pub sessions: PathBuf,
    pub worker: PathBuf,
    pub session: String,
    pub words: String,
    /// The part of `words` that replaces the memory recalled for them.
    pub correction: Option<String>,
}

struct Wall;
impl Clock for Wall {
    fn now(&self) -> At {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        At(since.unwrap().as_millis() as u64)
    }
}

/// Harbor lets its agent read and use the shell. Every other act is refused,
/// including the memory tools that the other core offered in this session.
struct House;
impl Rules for House {
    fn may(&self, _: &SessionKey, call: &Call, _: bool) -> Option<bool> {
        Some(call.act.kind == Kind::Read || call.tool == "shell")
    }
}

fn classify(tool: &str) -> Kind {
    if catalog::is_read(tool) {
        Kind::Read
    } else {
        Kind::Outward
    }
}

/// Answer the words in the saved session and return the final answer.
pub async fn serve(job: Job) -> String {
    let version = env!("CARGO_PKG_VERSION").parse().unwrap();
    let contract = Contract::read(&job.product, &version).unwrap();
    let agent = contract.agents.iter().find(|a| a.id == job.agent).unwrap();
    let key = SessionKey {
        owner: Owner::new(&contract.name, "local", &agent.id).unwrap(),
        name: job.session,
    };
    let hidden = ["ICARUS_BASE_URL", "ICARUS_API_KEY"].map(|name| std::env::var(name).unwrap());
    let db = Sessions::at(&job.sessions).with_hidden(hidden.to_vec());
    let seat = Arc::new(
        FileSeat::open(job.sessions.join("engines.json"))
            .unwrap()
            .with_kind_policy(|engine, _, kind| engine == "moirai" && kind == "memory"),
    );

    let saved = db.entries(&key).unwrap().items;
    let Entry::Opened(opening) = saved[0].event.clone() else {
        panic!("the session has no opening");
    };
    let recall = Recall::new(seat.clone());
    let notes: Vec<_> = saved
        .into_iter()
        .filter_map(|item| match item.event {
            Entry::Note(plug, note) if plug.starts_with("moirai.") => Some(note),
            _ => None,
        })
        .collect();
    recall.restore(&key.owner, &key.name, &notes);
    let mut plugs = Plugs::default();
    plugs.heard.push(Box::new(recall));
    psyche_cognition::moirai::require(&mut plugs);

    let clock = Arc::new(Wall);
    let model = Gateway::from_env(opening.format, "harbor".into(), clock, |_| {}).unwrap();
    let journals = db.clone();
    let mut parts = Parts::new(
        Arc::new(model),
        Gate::new(Box::new(House)),
        move |key: &SessionKey| {
            journals
                .resume(key)
                .map_err(|e| StoreError::Unsure(e.to_string()))
        },
    );
    let folder = PathBuf::from(&opening.grant.folder);
    parts.hands = Some(Arc::new(
        Hands::new(key.clone(), folder, job.worker).with_confinement(true),
    ));
    parts.classify = classify;
    parts.hidden = hidden.to_vec();
    parts.plugs = Dispatcher::new(plugs).unwrap();
    parts.seat = Some(seat.clone());

    let first = Some((job.words.clone(), Delivery::Boundary));
    let live = Icarus::new(parts)
        .open(key.clone(), *opening, How::Resume, first)
        .await
        .unwrap();
    let mut events = live.events();
    let answer = loop {
        match events.recv().await.expect("the session closed early").kind {
            EventKind::Ended { answer, why } => break answer.expect(&why),
            EventKind::Failure(reason) => panic!("{reason}"),
            _ => {}
        }
    };
    live.close().await.unwrap();

    if let Some(quote) = job.correction {
        let old = recalled(&db.entries(&key).unwrap().items);
        let line = spoken(&db, &key.owner, &job.words).await;
        Remember::new(seat)
            .replace(&key.owner, old, &line, &quote, Wall.now())
            .await
            .unwrap();
    }
    answer
}

/// Where the last recalled fact is kept, as Moirai noted it in the journal.
fn recalled(items: &[Item]) -> FactPlace {
    items
        .iter()
        .rev()
        .find_map(|item| match &item.event {
            Entry::Note(plug, note) if plug == "moirai.heard" => {
                let body: Value = serde_json::from_str(&note.text).unwrap();
                FactPlace::from_fact(body["ids"][0][0].as_u64()?, &body["facts"][0])
            }
            _ => None,
        })
        .expect("nothing was recalled")
}

/// The recorded line in which the person said these words.
async fn spoken(db: &Sessions, owner: &Owner, words: &str) -> Line {
    for (source, _) in db.ended(owner).await.unwrap() {
        let stretch = db.stretch(owner, &source).await.unwrap().unwrap();
        for line in stretch.lines {
            if matches!(&line.what, What::Said { by: By::Person, text } if text == words) {
                return line;
            }
        }
    }
    panic!("the words were not recorded");
}
