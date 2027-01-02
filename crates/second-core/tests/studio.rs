// SPDX-License-Identifier: AGPL-3.0-only
//! A scenario of the studio on the shared clock and delivery ledger. Themis says
//! what runs and what was agreed, Daedalus orders the steps, and this core acts.

use psys_backend::{
    channel::{Channels, Outbound, Place, Sends},
    clock::{Clock, Misfire, Plan, When},
    delivery::{Deliveries, Found, Receipt, Sent},
    store::FileStore,
};
use psys_harness as daedalus;
use psys_method::studio::{
    Act, Available, Check, Clearance, Content, Definition, Delivery, Effect, Limits, Look, Looked,
    Probe, Refused, Run, Schedule, Step, Studio, Tool,
};
use psys_outlets::BoxFuture;
use psys_types::At;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

const HOUR: u64 = 3_600_000;
const WEEK: u64 = 7 * 24 * HOUR;
/// 2027-03-12T00:00:00Z, a Friday. The mail is due at 08:00 UTC.
const START: u64 = 1_804_809_600_000;

#[derive(Default)]
struct Post(Mutex<Vec<(String, String)>>);

impl Sends for Post {
    fn name(&self) -> &str {
        "mail"
    }
    fn send<'a>(&'a self, id: &'a str, message: &'a Outbound) -> BoxFuture<'a, Sent> {
        Box::pin(async move {
            let letter = (message.place.room.clone(), message.text.clone());
            self.0.lock().unwrap().push(letter);
            Sent::Delivered(Receipt {
                message: id.into(),
                at_ms: 1,
            })
        })
    }
    fn look_up<'a>(&'a self, _: &'a str, _: &'a Outbound) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Absent })
    }
}

struct Reader;

impl Probe for Reader {
    fn look<'a>(&'a self, look: Look<'a>) -> Looked<'a> {
        Box::pin(async move { Ok(format!("{} went well", look.step())) })
    }
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).into()).collect()
}

fn weekly(id: &str, to: &str) -> Definition {
    let step = |id: &str, uses: Option<&str>, needs: &[&str]| Step {
        id: id.into(),
        task: format!("Do the {id}"),
        uses: uses.map(Into::into),
        needs: set(needs),
        gives: set(&[id]),
        delivery: None,
    };
    let mut send = step("send", Some("mail.send"), &["digest"]);
    send.delivery = Some(Delivery {
        to: set(&[to]),
        content: Content::From(set(&["digest"])),
    });
    Definition {
        id: id.into(),
        name: "Client mail on Friday".into(),
        schedule: Some(Schedule {
            expression: "0 17 * * 5".into(),
            zone: "Asia/Seoul".into(),
        }),
        connections: set(&["mail"]),
        tools: set(&["mail.read", "mail.send"]),
        packs: set(&[]),
        steps: vec![
            send,
            step("digest", None, &["inbox"]),
            step("inbox", Some("mail.read"), &[]),
        ],
        limits: Limits {
            rounds: 1,
            minutes: 10,
            tokens: 20_000,
        },
        until: vec![Check::Artifact("digest".into())],
    }
}

struct Core {
    studio: Studio,
    available: Available,
    store: FileStore,
    channels: Channels,
    post: Arc<Post>,
    /// Deliveries that wait for a person.
    cards: Vec<String>,
}

impl Core {
    async fn turn_on(&mut self, definition: Definition) {
        let id = definition.id.clone();
        let schedule = definition.schedule.clone().unwrap();
        self.studio.draft(definition).unwrap();
        let trial = self.studio.dry_run(&id, &self.available, &Reader);
        let trial = trial.await.unwrap();
        self.studio.activate(&id, &self.available, &trial).unwrap();
        let Schedule { expression, zone } = schedule;
        let plan = Plan::new(When::Cron { expression, zone }, Misfire::CoalesceOne);
        let clock = Clock::new(&self.store);
        clock.put(&id, plan, At(START)).await.unwrap();
    }

    /// Run what is due. Returns the scenarios that were off.
    async fn tick(&mut self, now: u64) -> Vec<String> {
        let mut off = Vec::new();
        let fires = Clock::new(&self.store).poll(At(now)).await.unwrap().fires;
        for fire in fires {
            match self.studio.begin(&fire.schedule, &self.available) {
                Ok(run) => self.run(&run, &fire.id, now).await,
                Err(Refused::Off(id)) => off.push(id),
                Err(other) => panic!("{other}"),
            }
            Clock::new(&self.store).finish(&fire.id).await.unwrap();
        }
        off
    }

    async fn run(&mut self, run: &Run, fire: &str, now: u64) {
        let definition = &run.version().definition;
        let steps = definition.steps.iter().map(|step| {
            let needs: Vec<_> = step.needs.iter().map(String::as_str).collect();
            let plan = daedalus::Step::new(&step.id, &step.task).needs(&needs);
            let gives = step.gives.iter().map(|name| daedalus::Slot::file(name));
            gives.fold(plan, daedalus::Step::gives)
        });
        let route = daedalus::Route::method(daedalus::Method::Write, None);
        let plan = daedalus::Plan {
            envelope: daedalus::Envelope::new(route, &definition.name),
            cards: vec![],
            steps: steps.collect(),
        };
        for at in plan.order().unwrap() {
            let step = &definition.steps[at];
            let Some(delivery) = &step.delivery else {
                continue;
            };
            let to: Vec<_> = delivery.to.iter().map(String::as_str).collect();
            let act = Act {
                step: &step.id,
                tool: step.uses.as_deref().unwrap(),
                to: &to,
                text: "Two clients wrote.",
                from: &["digest"],
            };
            let clearance = self.studio.clear(run, act, &self.available).unwrap();
            if let Clearance::NeedsApproval(_) = clearance {
                self.cards.push(definition.id.clone());
                continue;
            }
            for room in &to {
                // The fire, the step and the recipient name the delivery, so a
                // repeat adds nothing.
                let id = format!("{fire}/{}/{room}", step.id);
                let place = Place {
                    channel: "mail".into(),
                    room: (*room).into(),
                    topic: None,
                };
                let letter = Outbound::text(place, act.text);
                let ledger = Deliveries::new(&self.store);
                ledger.enqueue(&id, &letter, At(now)).await.unwrap();
                let clock = || At(now);
                let sent = self.channels.deliver(&self.store, &id, &clock);
                sent.await.unwrap();
            }
        }
    }

    fn arrived(&self) -> Vec<String> {
        let letters = std::mem::take(&mut *self.post.0.lock().unwrap());
        letters.into_iter().map(|(to, _)| to).collect()
    }
}

#[tokio::test]
async fn a_weekly_scenario_keeps_its_agreement_and_stops_at_the_next_slot_once_off() {
    let dir = tempfile::tempdir().unwrap();
    let post = Arc::new(Post::default());
    let mut channels = Channels::default();
    channels.add_sender(post.clone()).unwrap();
    let tool = |effect, asks| Tool { effect, asks };
    let mut core = Core {
        studio: Studio::default(),
        available: Available {
            connections: set(&["mail"]),
            tools: BTreeMap::from([
                ("mail.read".into(), tool(Effect::Reads, false)),
                ("mail.send".into(), tool(Effect::Sends, true)),
            ]),
            packs: BTreeSet::new(),
        },
        store: FileStore::open(dir.path()).unwrap(),
        channels,
        post,
        cards: Vec::new(),
    };
    core.turn_on(weekly("clients", "me@desk.example")).await;
    // One with a limit and one without any run alike.
    let mut suppliers = weekly("suppliers", "us@desk.example");
    suppliers.limits = Limits::default();
    core.turn_on(suppliers).await;
    // Trying and turning on sent nothing.
    assert!(core.arrived().is_empty());

    // Nobody agreed yet, so both wait for a person.
    let first = START + 9 * HOUR;
    assert!(core.tick(first).await.is_empty());
    assert!(core.arrived().is_empty());
    assert_eq!(std::mem::take(&mut core.cards), ["clients", "suppliers"]);

    for (id, to) in [
        ("clients", "me@desk.example"),
        ("suppliers", "us@desk.example"),
    ] {
        let terms = weekly(id, to).steps[0].delivery.clone().unwrap();
        core.studio.agree(id, "send", &terms).unwrap();
    }
    core.tick(first + WEEK).await;
    assert_eq!(core.arrived(), ["me@desk.example", "us@desk.example"]);
    assert!(core.cards.is_empty());

    // The clock still fires. The scenario that is off does not start.
    core.studio.retire("clients").unwrap();
    assert_eq!(core.tick(first + 2 * WEEK).await, ["clients"]);
    assert_eq!(core.arrived(), ["us@desk.example"]);
    assert!(core.cards.is_empty());
}
