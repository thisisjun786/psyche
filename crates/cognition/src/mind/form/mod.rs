// SPDX-License-Identifier: MIT
//! Pure extraction for one owner. The host supplies live lines in session order,
//! runs each chunk's request, then at most one check returned by `read`.
//! Keep the same input snapshot until `finish`. No model can choose source IDs.
mod calendar;
mod evidence;
mod request;
#[cfg(test)]
mod tests;

use super::claim::{Claim, Moment};
use super::ports::Said;
use psyche_types::{Asked, Owner, Private};
use serde::Serialize;
use serde_json::{Value, json};
use std::ops::Range;

pub struct Model<'a> {
    pub owner: &'a Owner,
    pub model: &'a str,
    pub effort: &'a str,
}

pub struct Chunk<'a> {
    lines: &'a [Said],
    context: usize,
    background: Option<usize>,
    new: Range<usize>,
    fiction: bool,
}

/// Supply one world per call, including context. `already_read` counts preceding lines.
/// Numbers are one-based throughout this slice, so coverage notes concatenate.
/// 24 turns leaves room for two claims per turn plus 16 extra. Limit prose
/// to 8 KiB to keep dense turns small, but never split a single long source.
pub fn chunks(lines: &[Said], already_read: usize, fiction: bool) -> Vec<Chunk<'_>> {
    let mut result = Vec::new();
    let mut start = already_read;
    let mut background = None;
    let mut scanned = 0;
    while let Some(first) = lines.get(start) {
        for (i, row) in lines[scanned..start].iter().enumerate() {
            if row.session != first.session {
                background = None;
            } else if row.speaker.is_empty() {
                background = Some(scanned + i);
            }
        }
        scanned = start;
        let mut end = start + 1;
        let mut bytes = first.text.len();
        for row in lines[end..].iter().take(23) {
            bytes += row.text.len();
            if row.session != first.session || bytes > 8192 {
                break;
            }
            end += 1;
        }
        let mut context = start;
        for row in lines[..start].iter().rev().take(2) {
            if row.session != first.session || row.text.len() > 2048 {
                break;
            }
            context -= 1;
        }
        result.push(Chunk {
            lines,
            context,
            new: start..end,
            fiction,
            background: background.filter(|&i| i < context),
        });
        start = end;
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    WrongRequest,
    Unreadable,
    TooManyClaims,
    MissingOrExtraChecks,
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub enum Reason {
    NotNewLine,
    MissingText,
    MissingQuote,
    NoBoundedEvidence,
    QuoteNotFound,
    Unsupported,
}

#[derive(Clone, Debug, Serialize)]
pub struct Dropped {
    pub item: usize,
    pub line: Option<usize>,
    pub text: Option<String>,
    pub reason: Reason,
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Coverage {
    pub dropped: Vec<Dropped>,
    pub undrawn: Vec<usize>,
    pub unreviewed: Vec<Unreviewed>,
}

/// The check omitted or garbled this verdict. The claim survives with weaker labels.
#[derive(Clone, Debug, Serialize)]
pub struct Unreviewed {
    /// Zero-based index in the original extraction array.
    pub item: usize,
    pub line: usize,
}

#[derive(Debug)]
pub struct Formed {
    pub claims: Vec<Claim>,
    pub coverage: Coverage,
}

struct Entry {
    item: usize,
    line: usize,
    claim: Claim,
    number: Option<usize>,
}

pub struct Draft {
    entries: Vec<Entry>,
    check: Option<Private>,
    coverage: Coverage,
}

fn answer(expected: &Private, asked: &Asked<'_>) -> Result<Value, Error> {
    if asked.run != expected {
        return Err(Error::WrongRequest);
    }
    serde_json::from_str(&asked.answer.0).map_err(|_| Error::Unreadable)
}

impl Chunk<'_> {
    pub fn read(
        &self,
        model: &Model<'_>,
        asked: &Asked<'_>,
        learned_at: Moment,
    ) -> Result<Draft, Error> {
        let reply = answer(&self.request(model), asked)?;
        let items = reply["claims"].as_array().ok_or(Error::Unreadable)?;
        if items.len() > 64 {
            return Err(Error::TooManyClaims);
        }
        let mut entries = Vec::new();
        let mut review = Vec::new();
        let mut coverage = Coverage {
            undrawn: self.new.clone().map(|i| i + 1).collect(),
            ..Coverage::default()
        };
        for (item, raw) in items.iter().enumerate() {
            let line = raw["line"].as_u64().and_then(|n| usize::try_from(n).ok());
            let index = line
                .and_then(|n| n.checked_sub(1))
                .filter(|i| self.new.contains(i));
            let result = index.ok_or(Reason::NotNewLine).and_then(|i| {
                self.extract(i, raw, learned_at, model.owner)
                    .map(|(claim, doubtful)| (i, claim, doubtful))
            });
            match result {
                Ok((i, claim, doubtful)) => {
                    let number = doubtful.then(|| {
                        let number = review.len() + 1;
                        let mut proposal = json!({
                            "number":number,"line":i+1,"text":claim.text,
                            "kind":claim.kind
                        });
                        if claim.always {
                            proposal["always"] = json!(true);
                        }
                        if claim.origin.is_some() {
                            proposal["origin"] = json!(claim.origin);
                        }
                        if claim.relation.is_some() {
                            proposal["relation"] = json!(claim.relation);
                        }
                        if claim.held.from.is_some() || claim.held.to.is_some() {
                            proposal["from"] = raw["from"].clone();
                            proposal["through"] = raw["through"].clone();
                        }
                        review.push(proposal);
                        number
                    });
                    entries.push(Entry {
                        item,
                        line: i + 1,
                        claim,
                        number,
                    });
                }
                Err(reason) => coverage.dropped.push(Dropped {
                    item,
                    line,
                    text: raw["text"].as_str().map(|s| s.chars().take(512).collect()),
                    reason,
                }),
            }
        }
        let check = (!review.is_empty()).then(|| self.check(model, review));
        Ok(Draft {
            entries,
            check,
            coverage,
        })
    }
}

impl Draft {
    pub fn checks(&self) -> &[Private] {
        self.check.as_slice()
    }

    /// Only a unique, well-formed verdict may reject a claim.
    pub fn finish(&self, replies: &[Asked<'_>]) -> Result<Formed, Error> {
        let reply = match (&self.check, replies) {
            (Some(run), [asked]) => answer(run, asked)?,
            (None, []) => json!({"verdicts":[]}),
            _ => return Err(Error::MissingOrExtraChecks),
        };
        let verdicts = reply["verdicts"].as_array().ok_or(Error::Unreadable)?;
        if !reply.as_object().is_some_and(|o| o.len() == 1) {
            return Err(Error::Unreadable);
        }
        let mut claims = Vec::new();
        let mut coverage = self.coverage.clone();
        for entry in &self.entries {
            let mut claim = entry.claim.clone();
            if let Some(number) = entry.number {
                let mut matches = verdicts.iter().filter(|v| v["number"] == number);
                let verdict = matches
                    .next()
                    .filter(|v| {
                        matches.next().is_none() && v.as_object().is_some_and(|o| o.len() == 2)
                    })
                    .and_then(|v| v["verdict"].as_str());
                match verdict {
                    Some("supported") => {}
                    Some("lower-label") => evidence::lower(&mut claim),
                    Some("unsupported") => {
                        coverage.dropped.push(Dropped {
                            item: entry.item,
                            line: Some(entry.line),
                            text: Some(claim.text),
                            reason: Reason::Unsupported,
                        });
                        continue;
                    }
                    _ => {
                        evidence::lower(&mut claim);
                        coverage.unreviewed.push(Unreviewed {
                            item: entry.item,
                            line: entry.line,
                        });
                    }
                }
            }
            coverage.undrawn.retain(|&n| n != entry.line);
            claims.push(claim);
        }
        coverage.dropped.sort_by_key(|d| d.item);
        Ok(Formed { claims, coverage })
    }
}
