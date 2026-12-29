// SPDX-License-Identifier: AGPL-3.0-only
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde_json::{Value, json};
use uuid::Uuid;

const RECORDS: usize = 6;
pub const RECORD_CHARS: usize = 2_400;
const SUMMARY_CHARS: usize = 500;
const PACK_CHARS: usize = 9_000;

pub struct QuotedItem<'a> {
    pub source: &'a str,
    pub date: &'a str,
    pub origin: &'a str,
    pub text: &'a str,
}

#[derive(Default)]
pub struct Sessions(Mutex<HashMap<Uuid, Session>>);

#[derive(Default, Clone)]
pub struct Session {
    conversation: Option<Uuid>,
    seen: Arc<Mutex<Seen>>,
}

#[derive(Default)]
struct Seen {
    epoch: u64,
    refs: HashSet<String>,
}

pub struct Search<'a> {
    session: &'a Session,
    epoch: u64,
}

impl Sessions {
    pub fn conversation(&self, id: Uuid) -> Session {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_insert_with(|| Session {
                conversation: Some(id),
                ..Session::default()
            })
            .clone()
    }
}

pub enum Hit<'a> {
    Plain(Value),
    Outside(QuotedItem<'a>),
}

/// Provenance from the index, independent of the displayed reference or quotation.
pub enum Source<Id> {
    /// The conversation that originally contained the message.
    Message(Uuid),
    /// The same node identity used by the host's active summaries.
    Summary(Id),
    /// A record with neither message nor summary provenance.
    Record,
}

pub struct Budget<'a> {
    /// Exclusive, like the limit on explicit search results.
    pub byte_limit: usize,
    pub token_limit: u64,
    /// Measure the complete serialized result with the caller's tokenizer.
    pub count_tokens: &'a dyn Fn(&str) -> u64,
}

enum Packing<'a> {
    Explicit(usize),
    Automatic(Budget<'a>),
}

impl Session {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn begin(&self) -> Search<'_> {
        Search {
            session: self,
            epoch: self.seen().epoch,
        }
    }

    pub fn compacted(&self, system: &str, lines: &[String]) {
        let mut seen = self.seen();
        seen.epoch += 1;
        seen.refs.retain(|reference| {
            contains_ref(system, reference)
                || lines.iter().any(|line| contains_ref(line, reference))
        });
    }

    /// Drops refs returned only by a discarded search attempt so its retry can return them again.
    pub fn forget_refs(&self, refs: &[String]) {
        let mut seen = self.seen();
        for reference in refs {
            seen.refs.remove(reference);
        }
    }
}

fn contains_ref(text: &str, reference: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_');
    text.match_indices(reference).any(|(at, _)| {
        let before = &text[..at];
        (!before.ends_with(part) || before.ends_with("\\n") || before.ends_with("\\t"))
            && !text[at + reference.len()..].starts_with(part)
    })
}

impl Search<'_> {
    /// Pack a ranked prefix for automatic injection. Use [`Sessions::conversation`]
    /// to identify the current conversation. Without it or a fitting hit, send nothing.
    /// Plain bodies come from `excerpt`, quoted bodies from [`QuotedItem::text`].
    /// Skip ineligible and oversized records, then stop at the first pack overflow.
    pub fn pack_automatic<'a, Id: Eq>(
        self,
        hits: impl Iterator<Item = (Source<Id>, Hit<'a>)>,
        active_summaries: &[Id],
        remaining: i32,
        missing: Option<String>,
        budget: Budget<'_>,
        format_outside: impl Fn(&[QuotedItem<'_>]) -> String,
    ) -> Option<(Value, Vec<String>)> {
        let current = self.session.conversation?;
        if remaining <= 0 {
            return None;
        }
        let eligible = hits.filter_map(|(source, hit)| {
            match &source {
                Source::Message(id) if *id == current => return None,
                Source::Summary(id) if active_summaries.contains(id) => return None,
                _ => {}
            }
            let body = match &hit {
                Hit::Plain(v) => {
                    match v["kind"].as_str() {
                        Some("msg") if !matches!(source, Source::Message(_)) => return None,
                        Some("sum") if !matches!(source, Source::Summary(_)) => return None,
                        _ => {}
                    }
                    v["excerpt"].as_str()?
                }
                Hit::Outside(item) => item.text,
            };
            (!body.trim().is_empty()).then_some(hit)
        });
        let (answer, refs) = self.pack(
            eligible,
            remaining,
            missing,
            Packing::Automatic(budget),
            format_outside,
        );
        (!refs.is_empty()).then_some((answer, refs))
    }

    /// Explicit search may skip a large result to return smaller matches.
    pub fn pack_with_refs<'a>(
        self,
        hits: impl Iterator<Item = Hit<'a>>,
        remaining: i32,
        missing: Option<String>,
        byte_limit: usize,
        format_outside: impl Fn(&[QuotedItem<'_>]) -> String,
    ) -> (Value, Vec<String>) {
        self.pack(
            hits,
            remaining,
            missing,
            Packing::Explicit(byte_limit),
            format_outside,
        )
    }

    fn pack<'a>(
        self,
        hits: impl Iterator<Item = Hit<'a>>,
        mut remaining: i32,
        missing: Option<String>,
        packing: Packing<'_>,
        format_outside: impl Fn(&[QuotedItem<'_>]) -> String,
    ) -> (Value, Vec<String>) {
        let mut answer = json!({"hits": []});
        let mut refs = Vec::new();
        if let Some(why) = missing {
            answer["vector_leg"] = json!(format!("missing: {why}"));
            if !packing.fits(&answer) {
                answer["vector_leg"] = json!("missing");
            }
        }
        let mut seen = self.session.seen();
        if seen.epoch != self.epoch {
            return (answer, refs);
        }
        let mut outside = Vec::new();
        let mut memories = 0;
        for hit in hits {
            let (reference, memory) = match &hit {
                Hit::Outside(q) => (q.source, true),
                Hit::Plain(v) => {
                    let Some(reference) = v["ref"].as_str() else {
                        continue;
                    };
                    (
                        reference,
                        matches!(v["kind"].as_str(), Some("msg" | "sum" | "line" | "page")),
                    )
                }
            };
            if memory && (memories == RECORDS || seen.refs.contains(reference)) {
                continue;
            }
            let reference = reference.to_owned();
            let mut next = answer.clone();
            let quoted = matches!(hit, Hit::Outside(_));
            match hit {
                Hit::Plain(value) => {
                    let cap = if value["kind"] == "sum" {
                        SUMMARY_CHARS
                    } else {
                        RECORD_CHARS
                    };
                    if value.to_string().chars().count() > cap {
                        continue;
                    }
                    next["hits"].as_array_mut().unwrap().push(value);
                }
                Hit::Outside(item) => {
                    if format_outside(std::slice::from_ref(&item)).chars().count() > RECORD_CHARS {
                        continue;
                    }
                    outside.push(item);
                    next["external"] = json!(format_outside(&outside));
                }
            }
            if !packing.fits(&next) {
                if matches!(packing, Packing::Automatic(_)) {
                    break;
                }
                if quoted {
                    outside.pop();
                }
                continue;
            }
            if memory {
                seen.refs.insert(reference.clone());
                memories += 1;
            }
            refs.push(reference);
            answer = next;
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
        (answer, refs)
    }
}

impl Packing<'_> {
    fn fits(&self, answer: &Value) -> bool {
        let text = answer.to_string();
        let fits_size = |limit| text.len() < limit && text.chars().count() <= PACK_CHARS;
        match self {
            Self::Explicit(limit) => fits_size(*limit),
            Self::Automatic(budget) => {
                fits_size(budget.byte_limit) && (budget.count_tokens)(&text) <= budget.token_limit
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Source::*;

    const TEST_RESULT_MAX: usize = 32 * 1024;

    fn fmt(items: &[QuotedItem<'_>]) -> String {
        items
            .iter()
            .enumerate()
            .map(|(n, item)| {
                format!(
                    "[{}] source: {} | date: {} | from: {}\n> {}",
                    n + 1,
                    item.source,
                    item.date,
                    item.origin,
                    item.text
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn hit(kind: &str, n: usize, text: &str) -> Hit<'static> {
        Hit::Plain(json!({"kind":kind,"ref":format!("{kind}:{n}"),"excerpt":text}))
    }

    fn quote<'a>(source: &'a str, text: &'a str) -> Hit<'a> {
        Hit::Outside(QuotedItem {
            source,
            date: "2031-05-08",
            origin: "sample",
            text,
        })
    }

    const HERE: Uuid = Uuid::from_u128(1);
    const ELSEWHERE: Uuid = Uuid::from_u128(2);
    const BUDGET: Budget<'static> = Budget {
        byte_limit: TEST_RESULT_MAX,
        token_limit: 20,
        count_tokens: &|_| 1,
    };

    fn automatic<'a>(
        session: &Session,
        hits: impl IntoIterator<Item = (Source<u64>, Hit<'a>)>,
        active: &[u64],
        budget: Budget<'_>,
    ) -> Option<(Value, Vec<String>)> {
        session
            .begin()
            .pack_automatic(hits.into_iter(), active, 6, None, budget, fmt)
    }

    #[test]
    fn automatic_uses_conversation_and_summary_identity_on_both_paths() {
        let session = Sessions::default().conversation(HERE);
        let unidentified = [
            (Record, hit("msg", 1, "Friday.")),
            (Record, hit("sum", 2, "Agenda.")),
        ];
        assert!(automatic(&session, unidentified, &[7], BUDGET).is_none());
        let candidates = || {
            [
                (Message(HERE), hit("msg", 1, "Friday.")),
                (Message(HERE), quote("a", "Friday.")),
                (Summary(7), hit("sum", 2, "Agenda.")),
                (Summary(7), quote("b", "Agenda.")),
                (Message(ELSEWHERE), hit("msg", 3, "Friday.")),
                (Summary(8), quote("c", "Agenda.")),
                (Message(ELSEWHERE), quote("d", "Friday.")),
                (Summary(9), hit("sum", 4, "Agenda.")),
            ]
        };
        let (_, refs) = automatic(&session, candidates(), &[7], BUDGET).unwrap();
        assert_eq!(refs, ["msg:3", "c", "d", "sum:4"]);
        let (_, refs) = session.begin().pack_with_refs(
            candidates().into_iter().map(|(_, hit)| hit),
            6,
            None,
            TEST_RESULT_MAX,
            fmt,
        );
        assert_eq!(refs, ["msg:1", "a", "sum:2", "b"]);
    }

    #[test]
    fn automatic_needs_a_current_session_and_room_for_the_first_result_with_its_header() {
        let pack = |search: Search<'_>, remaining, token_limit| {
            search.pack_automatic::<u64>(
                [(Message(ELSEWHERE), hit("msg", 1, "Body."))].into_iter(),
                &[],
                remaining,
                Some("offline".into()),
                Budget {
                    token_limit,
                    count_tokens: &|s| {
                        u64::from(s.contains("vector_leg")) + u64::from(s.contains("Body."))
                    },
                    ..BUDGET
                },
                fmt,
            )
        };
        assert!(pack(Session::default().begin(), 1, 2).is_none());
        let session = Sessions::default().conversation(HERE);
        let stale = session.begin();
        session.compacted("", &[]);
        assert!(pack(stale, 1, 2).is_none());
        assert!(pack(session.begin(), 0, 2).is_none());
        assert!(pack(session.begin(), 1, 0).is_none());
        assert!(pack(session.begin(), 1, 1).is_none());
        let (answer, refs) = pack(session.begin(), 1, 2).unwrap();
        assert_eq!(answer["vector_leg"], "missing: offline");
        assert_eq!(refs, ["msg:1"]);
    }

    #[test]
    fn automatic_skips_blank_bodies_before_formatting_or_marking_refs() {
        let session = Sessions::default().conversation(HERE);
        let (answer, refs) = automatic(
            &session,
            [
                (Message(ELSEWHERE), hit("msg", 1, "")),
                (Summary(8), hit("sum", 2, " \n\t")),
                (Record, hit("page", 3, "\u{3000}")),
                (Record, Hit::Plain(json!({"kind":"line","ref":"line:4"}))),
                (Record, quote("a", "\t ")),
                (Record, quote("a", "Kept.")),
                (Record, hit("page", 3, "Kept.")),
            ],
            &[],
            BUDGET,
        )
        .unwrap();
        assert_eq!(refs, ["a", "page:3"]);
        assert_eq!(answer["hits"][0]["excerpt"], "Kept.");
        assert!(answer["external"].as_str().unwrap().ends_with("> Kept."));
    }

    #[test]
    fn automatic_stops_at_the_first_byte_overflow_even_if_the_next_hit_fits() {
        let session = Sessions::default().conversation(HERE);
        let text = "한".repeat(40);
        let candidates = || {
            [
                (Record, quote("a", &text)),
                (Record, hit("line", 2, "Fits.")),
            ]
        };
        let budget = Budget {
            byte_limit: 120,
            ..BUDGET
        };
        assert!(automatic(&session, candidates(), &[], budget).is_none());
        let (_, refs) = session.begin().pack_with_refs(
            candidates().into_iter().map(|(_, hit)| hit),
            6,
            None,
            120,
            fmt,
        );
        assert_eq!(refs, ["line:2"]);
    }

    #[test]
    fn automatic_charges_the_whole_framed_prefix_and_marks_only_what_fit() {
        let session = Sessions::default().conversation(HERE);
        let candidates = || {
            [
                (Record, hit("line", 1, "First.")),
                (Record, quote("a", "Second.")),
                (Record, hit("line", 3, "Third.")),
            ]
        };
        let measure = |text: &str| {
            let framed = text.contains("source: a") && text.contains(r#""external""#);
            2 + u64::from(text.contains("First.")) + 4 * u64::from(framed)
        };
        let pack = || {
            automatic(
                &session,
                candidates(),
                &[],
                Budget {
                    token_limit: 6,
                    count_tokens: &measure,
                    ..BUDGET
                },
            )
            .unwrap()
        };
        let (first, refs) = pack();
        assert_eq!(refs, ["line:1"]);
        assert!(first.get("external").is_none());
        let (_, refs) = pack();
        assert_eq!(refs, ["a", "line:3"]);
    }

    #[test]
    fn automatic_stops_at_the_character_quota_and_skips_oversized_records() {
        let session = Sessions::default().conversation(HERE);
        let text = "x".repeat(2_100);
        let candidates = [(Summary(7), hit("sum", 0, &text))]
            .into_iter()
            .chain((1..=5).map(|n| (Record, hit("line", n, &text))))
            .chain([(Record, hit("line", 6, "Fits."))]);
        let (_, refs) = automatic(&session, candidates, &[], BUDGET).unwrap();
        assert_eq!(refs, ["line:1", "line:2", "line:3", "line:4"]);
    }

    #[test]
    fn a_late_search_cannot_restore_a_withdrawn_hit_or_hide_its_revision() {
        let session = Session::default();
        let stale = session.begin();
        session.compacted("", &[]);
        let (answer, receipts) = stale.pack_with_refs(
            [hit("line", 7, "Old version"), hit("line", 8, "Withdrawn")].into_iter(),
            6,
            None,
            TEST_RESULT_MAX,
            fmt,
        );
        let (next, refs) = session.begin().pack_with_refs(
            [hit("line", 7, "Revised")].into_iter(),
            6,
            None,
            TEST_RESULT_MAX,
            fmt,
        );
        assert_eq!(refs, ["line:7"]);
        assert_eq!(next["hits"][0]["excerpt"], "Revised");
        assert_eq!(answer["hits"], json!([]));
        assert!(receipts.is_empty());
    }

    #[test]
    fn recall_counts_the_encoded_result_and_only_marks_what_fit() {
        for (symbol, expected) in [('a', 4), ('\u{10000}', 3)] {
            let session = Session::default();
            let text = symbol.to_string().repeat(2100);
            let pack = || {
                session
                    .begin()
                    .pack_with_refs(
                        (0..6).map(|n| hit("line", n, &text)),
                        10,
                        None,
                        TEST_RESULT_MAX,
                        fmt,
                    )
                    .0
            };
            let first = pack();
            assert_eq!(first["hits"].as_array().unwrap().len(), expected);
            assert!(first.to_string().chars().count() <= 9000);
            assert!(first.to_string().len() < TEST_RESULT_MAX);
            assert_eq!(pack()["hits"].as_array().unwrap().len(), 6 - expected);
            assert_eq!(pack(), json!({"hits":[]}));
        }
    }

    #[test]
    fn recall_applies_the_requested_limit_to_work_and_quoted_hits_together() {
        let session = Session::default();
        let pack = || {
            session
                .begin()
                .pack_with_refs(
                    [
                        hit("goal", 1, "Work."),
                        quote("msg:a", "Outside."),
                        hit("todo", 2, "Check."),
                        hit("decision", 3, "Keep."),
                    ]
                    .into_iter(),
                    2,
                    None,
                    TEST_RESULT_MAX,
                    fmt,
                )
                .0
        };
        let first = pack();
        assert_eq!(first["hits"].as_array().unwrap().len(), 1);
        assert_eq!(first["hits"][0]["ref"], "goal:1");
        assert!(
            first["external"]
                .as_str()
                .unwrap()
                .contains("source: msg:a")
        );
        let next = pack();
        assert!(next.get("external").is_none());
        assert_eq!(next["hits"].as_array().unwrap().len(), 2);
        assert_eq!(next["hits"][0]["ref"], "goal:1");
        assert_eq!(next["hits"][1]["ref"], "todo:2");
    }

    #[test]
    fn recall_caps_summaries_and_quotes_external_text_once() {
        let session = Session::default();
        let pack = || {
            session
                .begin()
                .pack_with_refs(
                    [
                        hit("sum", 1, &"x".repeat(500)),
                        hit("sum", 2, "Short."),
                        hit("line", 3, &"x".repeat(2400)),
                        quote("line:4", "Sample."),
                        hit("goal", 1, "Work."),
                    ]
                    .into_iter(),
                    10,
                    None,
                    TEST_RESULT_MAX,
                    fmt,
                )
                .0
        };
        let first = pack();
        assert_eq!(first["hits"].as_array().unwrap().len(), 2);
        assert_eq!(first["hits"][0]["ref"], "sum:2");
        assert!(
            first["external"]
                .as_str()
                .unwrap()
                .contains("source: line:4")
        );
        assert_eq!(
            pack(),
            json!({"hits":[{"kind":"goal","ref":"goal:1","excerpt":"Work."}]})
        );
    }
}
