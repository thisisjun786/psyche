// SPDX-License-Identifier: AGPL-3.0-only
//! Global offsets count pairs. Each owner has a contiguous, one-based record sequence.
use std::time::Instant;

use psys_cognition::mind::{
    claim::{Claim, Kind, Moment, Quote, Ref, Relation, Span},
    ports::{Batch, Mark, Said, View},
};
use psys_outlets::Owner;
use serde_json::json;

use super::Result;

pub(super) const DIMS: usize = 384;
const SHARES: [u32; 8] = [60, 15, 8, 5, 4, 3, 3, 2];

// Within each hundred pairs, owners occupy consecutive slices of these lengths.
fn records(offset: u32, owner: usize) -> u32 {
    let before: u32 = SHARES[..owner].iter().sum();
    let tail = (offset % 100).saturating_sub(before).min(SHARES[owner]);
    offset / 100 * SHARES[owner] + tail
}

pub(super) fn owner(index: usize) -> Result<Owner> {
    Owner::new("timing", &format!("o{index}"), "recall").ok_or_else(|| "invalid owner".into())
}

async fn full_mark(view: &impl View) -> Result<Mark> {
    let mut primary = Mark::default();
    for index in 0..SHARES.len() {
        let mark = view.mark(&owner(index)?).await.map_err(|e| e.0)?;
        if mark.record != u64::from(records(200_000, index)) {
            return Err(format!("expected full 200000-pair load, o{index} has {mark:?}").into());
        }
        if index == 0 {
            primary = mark;
        }
    }
    Ok(primary)
}

// SplitMix64, with independent streams for topic centres, lines, claims and queries.
fn uniform(state: &mut u64) -> f32 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    let [hi, lo, ..] = (z ^ (z >> 31)).to_be_bytes();
    (f32::from(u16::from_be_bytes([hi, lo])) + 0.5) / 65_536.0
}

#[path = "deep.rs"]
mod tree;
pub(super) use tree::deep;

fn gaussian(mut seed: u64) -> Vec<f32> {
    let mut out = Vec::with_capacity(DIMS);
    for _ in 0..DIMS / 2 {
        let radius = (-2.0 * uniform(&mut seed).ln()).sqrt();
        let (sin, cos) = (std::f32::consts::TAU * uniform(&mut seed)).sin_cos();
        out.extend([radius * sin, radius * cos]);
    }
    out
}

fn normalize(v: &mut [f32]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in v {
        *x /= norm;
    }
}

pub(super) struct Record {
    seq: u32,
    topic: u32,
    centre: Vec<f32>,
    seed: u64,
}

impl Record {
    pub(super) fn new(index: usize, seq: u32) -> Result<Self> {
        let namespace = u64::try_from(index)? << 48;
        let topic = (seq.wrapping_mul(2_654_435_761) >> 8) % (SHARES[index] * 25 / 3);
        let mut centre = gaussian(namespace | u64::from(topic));
        normalize(&mut centre);
        Ok(Self {
            seq,
            topic,
            centre,
            seed: namespace | u64::from(seq),
        })
    }

    fn embedding(&self, stream: u64) -> Vec<f32> {
        let mut v = gaussian(self.seed | (stream << 32));
        for (x, c) in v.iter_mut().zip(&self.centre) {
            *x = *c + 0.05 * *x;
        }
        normalize(&mut v);
        v
    }

    pub(super) fn query(&self) -> Vec<f32> {
        self.embedding(3)
    }

    pub(super) fn words(&self) -> String {
        format!("project{} review", self.topic)
    }

    pub(super) fn span(&self) -> Span {
        let start = 1_600_000_000_000 + i64::from(self.seq) * 60_000;
        Span {
            from: Some(Moment(start)),
            to: Some(Moment(start + 60_000)),
        }
    }

    pub(super) fn append(&self, batch: &mut Batch) -> Result<()> {
        let seq = u64::from(self.seq);
        let source = Ref {
            id: format!("line-{seq}"),
            revision: 1,
        };
        let subject = format!("person{}", seq % 5003);
        let object = format!("project{}", self.topic);
        let text = format!(
            "{subject} scheduled a design review for {object} in room {}.",
            seq % 71
        );
        let held = self.span();
        let at = held.from.ok_or("missing start")?;
        let line = Said {
            of: None,
            utc_offset_min: None,
            source: source.clone(),
            session: format!("session-{}", (seq - 1) / 50),
            place: (seq - 1) % 50,
            speaker: "user".into(),
            person: false,
            other: false,
            at,
            text: format!("{text} Please update the team calendar."),
        };
        let claim = Claim {
            confidence: None,
            other: false,
            visibility: Default::default(),
            layer: Default::default(),
            revision_state: None,
            kind: Kind::Event,
            fiction: false,
            holder: line.speaker.clone(),
            origin: None,
            evidence: vec![Quote {
                line: source,
                start: 0,
                end: u32::try_from(text.len())?,
            }],
            text,
            about: vec![subject.clone(), object.clone()],
            relation: Some(Relation {
                subject,
                predicate: "reviews".into(),
                object,
            }),
            held,
            said_at: Some(at),
            utc_offset_min: line.utc_offset_min,
            held_utc_offset_min: None,
            learned_at: at,
            derived_from: Vec::new(),
            replaces: None,
        };
        batch.said.push((line, self.embedding(1)));
        batch.claims.push((seq, claim, self.embedding(2)));
        batch.upto.record = seq;
        Ok(())
    }
}

pub(super) async fn load(view: &impl View, start: u32, count: u32) -> Result<()> {
    let end = start.checked_add(count).ok_or("offset overflow")?;
    let clock = Instant::now();
    for index in 0..SHARES.len() {
        let first = records(start, index);
        let last = records(end, index);
        if first == last {
            continue;
        }
        let owner = owner(index)?;
        let mark = view.mark(&owner).await.map_err(|e| e.0)?;
        if mark.record < u64::from(first) || mark.withdrawal != 0 {
            return Err(format!("o{index}: expected prefix {first}, found {mark:?}").into());
        }
        // A previous invocation may have committed only some of the owner batches.
        if mark.record >= u64::from(last) {
            continue;
        }
        let mut next = u32::try_from(mark.record)?;
        while next < last {
            let mut batch = Batch::default();
            for seq in next + 1..=last.min(next + 500) {
                Record::new(index, seq)?.append(&mut batch)?;
                next = seq;
            }
            view.apply(&owner, &batch).await.map_err(|e| e.0)?;
            eprintln!("o{index} committed {next}/{last}");
        }
    }
    println!(
        "pairs=[{start},{end}) load_s={:.3}",
        clock.elapsed().as_secs_f64()
    );
    Ok(())
}

pub(super) async fn withdraw(view: &impl View, size: u64, recovered: bool) -> Result<()> {
    let samples = if recovered {
        1
    } else if size == 1 {
        100
    } else {
        20
    };
    let owner = owner(0)?;
    let initial = full_mark(view).await?;
    // Each withdrawal advances the cursor by one line, across invocations.
    let end = initial
        .withdrawal
        .checked_add(samples * size)
        .filter(|&n| n < initial.record)
        .ok_or("insufficient lines for withdrawals and a surviving control")?;
    let mut times = Vec::new();
    let mut mark = initial;
    for _ in 0..samples {
        let upto = Mark {
            record: mark.record,
            withdrawal: mark.withdrawal + size,
        };
        // Include the next untouched pair to detect over-deletion or empty reads.
        let seqs: Vec<_> = (mark.withdrawal + 1..=upto.withdrawal + 1).collect();
        let mut expected = Batch::default();
        for &seq in &seqs {
            Record::new(0, u32::try_from(seq)?)?.append(&mut expected)?;
        }
        let refs: Vec<_> = expected
            .said
            .iter()
            .map(|(l, _)| l.source.clone())
            .collect();
        let batch = Batch {
            fallen: refs[..refs.len() - 1].to_vec(),
            upto,
            ..Batch::default()
        };
        let verify = async |wanted_mark: Mark, offset: usize| -> Result<()> {
            let actual = view.mark(&owner).await.map_err(|e| e.0)?;
            let lines = view.lines(&owner, &refs, 0).await.map_err(|e| e.0)?;
            let claims = view.claims(&owner, &seqs).await.map_err(|e| e.0)?;
            let wanted = &expected.said[offset..];
            if actual != wanted_mark
                || lines.len() != wanted.len()
                || !wanted.iter().all(|(line, _)| lines.contains(line))
                || claims.len() != wanted.len()
                || !expected.claims[offset..].iter().all(|(seq, claim, _)| {
                    claims.iter().any(|c| c.seq == *seq && c.claim == *claim)
                })
            {
                return Err(format!(
                    "content or mark mismatch: expected {wanted_mark:?}, got {actual:?}"
                )
                .into());
            }
            Ok(())
        };
        if !recovered {
            verify(mark, 0).await?;
        }
        let start = Instant::now();
        view.apply(&owner, &batch).await.map_err(|e| e.0)?;
        times.push(start.elapsed());
        verify(upto, batch.fallen.len()).await?;
        mark = upto;
    }
    let report = json!({
        "first_apply_ms":times[0].as_secs_f64()*1000.0,
        "mode": "withdraw", "owner": owner.person(), "records": initial.record,
        "dims": DIMS, "batch_size": size, "first_line": initial.withdrawal + 1,
        "last_line": end, "withdrawal": mark.withdrawal, "verified_batches": samples,
        "apply": super::latency(times),
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
