// SPDX-License-Identifier: AGPL-3.0-only
//! A chat line against the request that the runtime makes from the same journal.
use psys_corpus::{
    dataset::{Bundle, Format as Files, Split},
    export::{Criteria, Export, Found, Originals, Seen as Collected},
    journal::{self, Session},
};
use psys_outlets::{
    BoxFuture,
    corpus::{Episode, Observation, Original, Step},
    replay::replay,
};
use psys_types::{events::Event, *};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

struct Words(HashMap<String, String>);

impl Originals for Words {
    fn find<'a>(&'a self, _: Original, source: &'a SourceRef) -> BoxFuture<'a, Found> {
        let found = self
            .0
            .get(&source.id)
            .cloned()
            .map_or(Found::Gone, Found::Text);
        Box::pin(async { found })
    }

    fn prompt<'a>(&'a self, _: &'a Episode, _: &'a Step) -> BoxFuture<'a, Found> {
        Box::pin(async { Found::Here })
    }
}

fn key() -> SessionKey {
    SessionKey {
        owner: Owner::new("desk", "person", "mara").unwrap(),
        name: "talk".into(),
    }
}

fn opening() -> Entry {
    let schema = r#"{"type":"object","properties":{"resume":{"type":"string"}}}"#;
    Entry::Opened(Box::new(Opening {
        affinity: key(),
        format: Format::Responses,
        model: "deepseek-flash".into(),
        effort: "low".into(),
        thinking: None,
        max_output: 10,
        lane: Lane("lane".into()),
        fixed: "be brief".into(),
        tail: String::new(),
        tools: vec![Tool {
            name: "read".into(),
            about: String::new(),
            schema: Json(schema.into()),
        }],
        shape: None,
        grant: grant(),
        parent: None,
    }))
}

fn grant() -> ChildGrant {
    ChildGrant {
        tools: Vec::new(),
        folder: "/work".into(),
        limits: Limits {
            turns: 1,
            retries: 1,
            deaths: 1,
            all_deaths: 1,
            ms: 1,
        },
    }
}

/// A conversation that goes as the dice say, with every request it made.
struct Talk {
    state: u64,
    items: Vec<Item>,
    run: u64,
    next: u64,
    queued: VecDeque<MessageId>,
    /// Calls that go on, and whether each is a child.
    open: Vec<(String, bool)>,
    unknown: Vec<String>,
    /// Lines with all results in, the calls that went on there and those whose
    /// end nobody knows.
    rests: Vec<(u64, Vec<String>, Vec<String>)>,
    results: Vec<u64>,
    /// The request behind the last answer of each turn.
    asked: Vec<Vec<(String, String)>>,
}

impl Talk {
    fn roll(&mut self, n: u64) -> u64 {
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        (self.state >> 11) % n
    }

    fn push(&mut self, event: Entry) -> u64 {
        let seq = self.items.len() as u64 + 1;
        self.items.push(Item {
            seq,
            revision: 1,
            at: At(seq),
            run: RunId(self.run),
            event,
        });
        seq
    }

    fn name(&mut self, what: &str) -> String {
        self.next += 1;
        format!("{what}-{}", self.next)
    }

    fn arrives(&mut self, delivery: Delivery) -> MessageId {
        let text = self.name("words");
        let id = MessageId(self.next);
        self.push(Entry::Words(Message {
            id,
            delivery,
            text,
            files: Vec::new(),
            speaker: None,
        }));
        id
    }

    fn says(&mut self) {
        let id = self.arrives(Delivery::Immediate);
        self.push(Entry::Placed(id));
    }

    fn answers(&mut self, blocks: Vec<Block>, end: Stop) {
        self.push(Entry::Answer {
            request: self.run,
            attempt: 1,
            answer: Answer {
                blocks,
                end: Some(end),
                native_stop: None,
            },
        });
    }

    fn settles(&mut self, id: String, child: bool, late: bool) {
        let text = format!("0123456789 {id}");
        if child {
            self.push(Entry::ChildSettled(ChildSettled {
                call_id: id,
                how: ChildHow::Done,
                result: text,
            }));
            return;
        }
        let how = if self.roll(5) == 0 {
            self.unknown.push(id.clone());
            How::Unknown
        } else {
            How::Done
        };
        let view = 0..text.len() - 1;
        let (from, gaps, files) = (Vec::new(), Vec::new(), Vec::new());
        let seq = self.push(if late {
            Entry::LateTool {
                id,
                text,
                how,
                view,
                from,
                gaps,
                repeats: vec![],
                files,
            }
        } else {
            Entry::ToolResult {
                id,
                text,
                how,
                view,
                from,
                gaps,
                repeats: vec![],
                files,
            }
        });
        self.results.push(seq);
    }

    /// What can happen while the model writes or between two requests.
    fn meanwhile(&mut self, resting: bool) {
        for _ in 0..self.roll(4) {
            match self.roll(5) {
                0 => {
                    let id = self.arrives(Delivery::Boundary);
                    self.queued.push_back(id);
                }
                1 if !self.open.is_empty() => {
                    let at = self.roll(self.open.len() as u64) as usize;
                    let (id, child) = self.open.remove(at);
                    self.settles(id, child, true);
                }
                2 if resting => {
                    let note = self.note();
                    self.push(Entry::Note("plug".into(), note));
                }
                3 if resting => {
                    if let Some(id) = self.queued.pop_front() {
                        self.push(Entry::Placed(id));
                    }
                }
                _ => {}
            }
        }
    }

    fn note(&mut self) -> Note {
        Note {
            text: self.name("note"),
            from: Vec::new(),
            seen: Seen::Everyone,
        }
    }

    fn rests(&mut self) {
        let mut open: Vec<_> = self.open.iter().map(|(id, _)| id.clone()).collect();
        // In the order of the calls.
        open.sort_by_key(|id| id.split_once('-').unwrap().1.parse::<u64>().unwrap());
        let last = self.items.len() as u64;
        self.rests.push((last, open, self.unknown.clone()));
    }

    fn shortens(&mut self) {
        let at = self.roll(self.rests.len() as u64) as usize;
        let (cut, open_calls, unknown_outcomes) = self.rests[at].clone();
        self.rests.drain(..at);
        let mut views = Vec::new();
        for seq in self.results.clone() {
            if self.roll(2) == 0 {
                views.push((seq, 0..4));
            }
        }
        let notes = (0..self.roll(3)).map(|_| self.note()).collect();
        let summary = self.name("summary");
        self.push(Entry::Shortened(Shortened {
            views,
            cut,
            summary,
            from: Vec::new(),
            notes,
            anchors: Anchors {
                open_calls,
                unanswered_questions: Vec::new(),
                unknown_outcomes,
            },
            reason: "full".into(),
            marked: true,
        }));
    }

    /// One turn up to an answer in words.
    fn turn(&mut self) {
        self.run += 1;
        self.says();
        for attempt in 1.. {
            self.rests();
            if self.roll(4) == 0 {
                self.shortens();
            }
            self.meanwhile(true);
            self.rests();
            let request = replay(&key(), &self.items).unwrap().1;
            self.push(Entry::Loop(Event::Ready { attempt }));
            self.meanwhile(false);
            match self.roll(6) {
                // The person breaks in.
                5 => self.says(),
                0 => {
                    self.push(Entry::Loop(Event::PowerOn));
                }
                1 => {
                    let text = self.name("cut");
                    self.answers(vec![Block::Text(text)], Stop::CutOff);
                }
                2 | 3 => self.calls(),
                _ => {
                    self.asked.push(flat(&request));
                    let text = self.name("answer");
                    self.answers(vec![Block::Text(text)], Stop::Done);
                    self.meanwhile(false);
                    return;
                }
            }
        }
    }

    fn calls(&mut self) {
        let calls: Vec<_> = (0..=self.roll(3)).map(|_| self.name("call")).collect();
        let blocks = calls.iter().map(|id| Block::Call {
            item_id: None,
            id: id.clone(),
            tool: "read".into(),
            args: Json("{}".into()),
        });
        self.answers(blocks.collect(), Stop::Calls);
        for id in calls {
            let child = self.roll(3) == 0;
            if child {
                let name = self.name("child");
                self.push(Entry::ChildStarted(ChildStarted {
                    call_id: id.clone(),
                    child: SessionKey { name, ..key() },
                    grant: grant(),
                    carry: None,
                    route: None,
                    brief: None,
                }));
            }
            if self.roll(2) == 0 {
                self.push(Entry::Pending { id: id.clone() });
                self.open.push((id, child));
            } else {
                self.settles(id, child, false);
            }
        }
    }
}

/// Who said what, whatever messages it is packed into.
fn flat(request: &Request) -> Vec<(String, String)> {
    let mut all = Vec::new();
    for message in &request.messages {
        if message.role == Role::Assistant {
            let blocks = message.blocks.iter().map(|block| match block {
                Block::Text(text) => text.clone(),
                Block::Call { id, .. } => format!("[{id}]"),
                other => panic!("{other:?}"),
            });
            all.push(("assistant".into(), blocks.collect()));
            continue;
        }
        all.extend(message.blocks.iter().map(|block| match block {
            Block::Text(text) => ("user".into(), text.clone()),
            Block::Result { id, text, .. } => ("tool".into(), format!("{id} {text}")),
            other => panic!("{other:?}"),
        }));
    }
    all
}

fn told(line: &Value) -> Vec<(String, String)> {
    let both = ["prompt", "completion"].map(|part| line[part].as_array().unwrap());
    let messages = both.into_iter().flatten().map(|message| {
        let text = |name: &str| message[name].as_str().unwrap().to_owned();
        let said = match &*text("role") {
            "tool" => format!("{} {}", text("tool_call_id"), text("content")),
            "assistant" => {
                let calls = message["tool_calls"].as_array().into_iter().flatten();
                let calls = calls.map(|call| format!("[{}]", call["id"].as_str().unwrap()));
                text("content") + &calls.collect::<String>()
            }
            _ => text("content"),
        };
        (text("role"), said)
    });
    messages.collect()
}

#[tokio::test]
async fn a_line_has_what_the_runtime_sent_however_the_talk_went() {
    let mut compared = 0;
    for seed in 1..=500_u64 {
        let mut talk = Talk {
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            items: Vec::new(),
            run: 1,
            next: 0,
            queued: VecDeque::new(),
            open: Vec::new(),
            unknown: Vec::new(),
            rests: Vec::new(),
            results: Vec::new(),
            asked: Vec::new(),
        };
        talk.push(opening());
        for _ in 0..4 {
            talk.turn();
        }
        let source = |item: &Item, part: usize| SourceRef {
            id: format!("line/{}/{part}", item.seq),
            revision: item.revision,
        };
        let key = key();
        let session = Session {
            seat: "seat",
            key: &key,
            items: &talk.items,
            inherited: 0,
            parent: None,
            source: &source,
        };
        // Read in pieces, as after a restart.
        let (mut steps, mut after) = (Vec::new(), None);
        while let Some(batch) = session.pages(after, 1 + seed as usize % 7).next() {
            steps.extend(batch.observations.into_iter().flat_map(|seen| seen.steps));
            after = steps.last().map(|step: &Step| step.address.position);
        }
        let episode = session.episode().unwrap();
        let words = journal::words(&talk.items).into_iter();
        let words =
            words.map(|(item, part, text)| (format!("seat/{}", source(item, part).id), text));
        let words = Words(words.collect());
        let mut export = Export::default();
        let seen = Collected::alone(Observation { episode, steps });
        export.take(&Criteria::default(), seen, &words).await;
        assert!(export.left_out.is_empty(), "{:?}", export.left_out);
        let bundle = Bundle::new(Files::Sft, &export).unwrap();
        let text = Split::ALL
            .map(|split| bundle.file(split).text.clone())
            .concat();
        let lines: Vec<Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), talk.asked.len(), "seed {seed}");
        for (line, asked) in lines.iter().zip(&talk.asked) {
            assert_eq!(
                line["prompt"][0],
                json!({"role": "system", "content": "be brief"})
            );
            let mut told = told(line);
            told.pop();
            assert_eq!(told[1..], asked[..], "seed {seed}");
            compared += 1;
        }
    }
    assert_eq!(compared, 2_000);
}
