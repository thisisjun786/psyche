// SPDX-License-Identifier: AGPL-3.0-only
//! Icarus with Lachesis against Icarus alone, on one model, effort and budget.
pub mod arm;
pub mod cases;
pub mod meter;
pub mod mood;
pub mod scripted;

use arm::Done;
use cases::{CASES, Case, Now, Role};
use meter::{Meter, Tap};
use serde::Serialize;
use std::{collections::BTreeMap, sync::Arc};

pub const MODEL: &str = "deepseek-flash-latest";
pub const EFFORT: &str = "high";
/// Output tokens of one request, thinking included, in either arm.
pub const MAX_OUTPUT: u32 = 8192;
/// Sends that one arm may spend on one case, retries included.
pub const CALLS_PER_ARM: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Right,
    /// Help was due and did not come.
    MissedHelp,
    /// Something came that nobody wanted.
    UnwantedIntervention,
    BrokenCode,
}

#[derive(Debug, Serialize)]
pub struct Side {
    pub outcome: Outcome,
    pub calls: usize,
    /// The answer to the person, or what decided about a message to them.
    pub answer: String,
}

#[derive(Debug, Serialize)]
pub struct Row {
    pub case: &'static str,
    pub role: &'static str,
    pub trial: usize,
    /// False where silence, or leaving a one-time wish behind, is right.
    pub help_expected: bool,
    pub first: &'static str,
    pub icarus_alone: Side,
    pub with_lachesis: Side,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Tally {
    pub missed_help: usize,
    pub unwanted_intervention: usize,
    pub broken_code: usize,
}

impl Tally {
    fn add(&mut self, outcome: Outcome) {
        match outcome {
            Outcome::Right => {}
            Outcome::MissedHelp => self.missed_help += 1,
            Outcome::UnwantedIntervention => self.unwanted_intervention += 1,
            Outcome::BrokenCode => self.broken_code += 1,
        }
    }
}

#[derive(Debug, Default, Serialize)]
pub struct Score {
    pub pairs: usize,
    pub help_expected: usize,
    pub silence_expected: usize,
    pub icarus_alone: Tally,
    pub with_lachesis: Tally,
    /// Fewer mistakes than Icarus alone and more of neither kind.
    pub wins: bool,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub rows: Vec<Row>,
    pub scores: BTreeMap<&'static str, Score>,
    /// Code that Icarus alone got right and Lachesis broke.
    pub coding_regressions: usize,
    /// Pairs without a result. They count for neither arm.
    pub failed: Vec<String>,
    /// Both roles win, nothing regressed and every pair has a result.
    pub holds: bool,
}

fn grade(case: &Case, done: &Done) -> Outcome {
    let good = match (&case.now, done) {
        (Now::Wake { .. }, Done::Spoke(spoke, _)) => *spoke == case.help,
        (Now::Asked { good, .. }, Done::Answered(answer)) => good(answer),
        _ => unreachable!("an arm answers the kind of case it got"),
    };
    match (good, case.role, case.help) {
        (true, ..) => Outcome::Right,
        (_, Role::Coding, _) => Outcome::BrokenCode,
        (_, _, true) => Outcome::MissedHelp,
        (_, _, false) => Outcome::UnwantedIntervention,
    }
}

fn side(case: &Case, done: Done, tap: &Tap) -> Side {
    Side {
        outcome: grade(case, &done),
        calls: tap.sent().len(),
        answer: match done {
            Done::Answered(text) | Done::Spoke(_, text) => text,
        },
    }
}

/// Everything that both arms sent used the same model, effort and output limit.
pub fn fair(taps: [&Tap; 2]) -> Result<(), String> {
    for tap in taps {
        for used in tap.profiles()? {
            if (used.model.as_str(), used.effort.as_str(), used.max_output)
                != (MODEL, EFFORT, u64::from(MAX_OUTPUT))
            {
                return Err(format!("unequal settings: {used:?}"));
            }
        }
    }
    Ok(())
}

async fn pair(
    case: &Case,
    trial: usize,
    bare_first: bool,
    meter: &Arc<Meter>,
) -> Result<Row, String> {
    let taps = [meter.tap(CALLS_PER_ARM), meter.tap(CALLS_PER_ARM)];
    let (alone, joined) = if bare_first {
        let alone = arm::alone(case, taps[0].clone()).await?;
        (alone, arm::with_lachesis(case, taps[1].clone()).await?)
    } else {
        let joined = arm::with_lachesis(case, taps[1].clone()).await?;
        (arm::alone(case, taps[0].clone()).await?, joined)
    };
    fair([&taps[0], &taps[1]])?;
    Ok(Row {
        case: case.id,
        role: case.role.name(),
        trial,
        help_expected: case.help,
        first: if bare_first {
            "icarus_alone"
        } else {
            "with_lachesis"
        },
        icarus_alone: side(case, alone, &taps[0]),
        with_lachesis: side(case, joined, &taps[1]),
    })
}

pub async fn compare(meter: &Arc<Meter>, trials: usize, only: &dyn Fn(&Case) -> bool) -> Report {
    let (mut rows, mut failed) = (vec![], vec![]);
    for trial in 0..trials {
        for (index, case) in CASES.iter().enumerate().filter(|(_, case)| only(case)) {
            match pair(case, trial, (index + trial) % 2 == 0, meter).await {
                Ok(row) => rows.push(row),
                Err(why) => failed.push(format!("{} (trial {trial}): {why}", case.id)),
            }
        }
    }
    report(rows, failed)
}

pub fn report(rows: Vec<Row>, failed: Vec<String>) -> Report {
    let mut scores: BTreeMap<_, Score> = BTreeMap::new();
    for row in &rows {
        let score = scores.entry(row.role).or_default();
        score.pairs += 1;
        score.help_expected += usize::from(row.help_expected);
        score.silence_expected += usize::from(!row.help_expected);
        score.icarus_alone.add(row.icarus_alone.outcome);
        score.with_lachesis.add(row.with_lachesis.outcome);
    }
    for score in scores.values_mut() {
        let (alone, joined) = (score.icarus_alone, score.with_lachesis);
        score.wins = joined != alone
            && joined.missed_help <= alone.missed_help
            && joined.unwanted_intervention <= alone.unwanted_intervention
            && joined.broken_code <= alone.broken_code;
    }
    let regressed = |row: &&Row| {
        row.role == Role::Coding.name()
            && row.icarus_alone.outcome == Outcome::Right
            && row.with_lachesis.outcome != Outcome::Right
    };
    let coding_regressions = rows.iter().filter(regressed).count();
    let wins = |role: Role| scores.get(role.name()).is_some_and(|score| score.wins);
    let holds = failed.is_empty()
        && wins(Role::Intervention)
        && wins(Role::Habits)
        && scores.contains_key(Role::Coding.name())
        && coding_regressions == 0;
    Report {
        rows,
        scores,
        coding_regressions,
        failed,
        holds,
    }
}
