// SPDX-License-Identifier: AGPL-3.0-only
//! Notice work that goes in circles. A failure only counts as repeated when the
//! same tool got much the same arguments, met the same problem and nothing
//! changed in between, so editing and testing in turns is never a repetition.
//! The result is only a note. It stops no call and no run.
use super::{Effect, FAILURES, Kind, Outcome, WorkGuards, effect};
use std::collections::HashSet;

/// The longest cycle of rounds that is compared.
const CYCLE: usize = 3;
/// Shared words, in percent, that make two sets of arguments alike.
const ALIKE: usize = 80;
/// The end of a long result names the problem.
const TAIL: usize = 4096;

pub(super) struct Call<'a> {
    pub tool: &'a str,
    pub args: &'a str,
    pub text: &'a str,
    pub how: Outcome,
}

/// The calls of one answer. Parallel calls are one attempt.
pub(super) struct Round<'a> {
    pub seq: u64,
    pub calls: Vec<Call<'a>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Repeat<'a> {
    Failure(&'a str),
    /// This many steps, over and over.
    Cycle(usize),
}

impl Repeat<'_> {
    pub fn text(&self) -> String {
        match self {
            Self::Failure(tool) => format!(
                "The {tool} tool failed {FAILURES} times with the same problem, and nothing changed in between. Unless you are waiting for something outside, find the cause and try a different approach."
            ),
            Self::Cycle(steps) => format!(
                "The same {steps} steps ran {FAILURES} times with the same results. Unless you are waiting for something outside, use what they showed and try a different approach."
            ),
        }
    }
}

pub(super) fn find<'a>(
    rounds: &[Round<'a>],
    guards: &WorkGuards,
    classify: fn(&str) -> Kind,
) -> Option<Repeat<'a>> {
    let last = rounds.last()?;
    if last.calls.iter().any(Call::waits) {
        return None;
    }
    let changed = |call: &Call<'_>| call.changed(guards, classify);
    for call in last.calls.iter().filter(|call| call.failed()) {
        let mut count = 0;
        for round in rounds.iter().rev() {
            // The same call has worked since, or the work is not the same.
            let over = |c: &Call<'_>| c.how == Outcome::Done && (c.same_input(call) || changed(c));
            if round.calls.iter().any(over) {
                break;
            }
            count += u32::from(round.calls.iter().any(|c| c.repeats(call)));
        }
        if count >= FAILURES {
            return Some(Repeat::Failure(call.tool));
        }
    }
    (2..=CYCLE)
        .find(|&steps| cycles(rounds, steps))
        .map(Repeat::Cycle)
}

/// Whether the last rounds are one sequence of `steps` rounds, three times over.
fn cycles(rounds: &[Round<'_>], steps: usize) -> bool {
    let whole = steps * FAILURES as usize;
    let Some(start) = rounds.len().checked_sub(whole) else {
        return false;
    };
    let rounds = &rounds[start..];
    (steps..whole).all(|at| rounds[at].same(&rounds[at - steps]))
        // One successful call again and again is how an agent waits.
        && !rounds[1..steps].iter().all(|round| round.same(&rounds[0]))
        && !rounds[..steps].iter().any(|r| r.calls.iter().any(Call::waits))
}

impl Round<'_> {
    fn same(&self, other: &Self) -> bool {
        self.calls.len() == other.calls.len()
            && self.calls.iter().zip(&other.calls).all(|(a, b)| {
                a.how == b.how
                    && a.same_input(b)
                    && match a.how {
                        Outcome::Done => a.text == b.text,
                        // A refusal is an answer, not a loop to break.
                        _ => a.failed() && same_problem(a.text, b.text),
                    }
            })
    }
}

impl Call<'_> {
    /// A refused permission is an answer, not a fault to work around.
    fn failed(&self) -> bool {
        matches!(self.how, Outcome::Failed | Outcome::Cut)
    }

    fn same_input(&self, other: &Self) -> bool {
        self.tool == other.tool && words(self.args).eq(words(other.args))
    }

    fn repeats(&self, other: &Self) -> bool {
        self.failed()
            && self.tool == other.tool
            && alike(self.args, other.args)
            && same_problem(self.text, other.text)
    }

    /// Whether this success may have changed what a failed call depends on.
    fn changed(&self, guards: &WorkGuards, classify: fn(&str) -> Kind) -> bool {
        if (guards.edits)(self.tool) {
            return true;
        }
        if (guards.runs)(self.tool) {
            return effect(self.args) != Effect::Look;
        }
        classify(self.tool) != Kind::Read
    }

    /// `sleep 60; gh pr checks` waits on purpose.
    fn waits(&self) -> bool {
        words(self.args).any(|word| word == "sleep")
    }
}

/// Spacing and JSON punctuation do not tell two sets of arguments apart.
fn words(args: &str) -> impl Iterator<Item = &str> {
    // `\n` and `\t` are escaped inside JSON text.
    args.split("\\n")
        .flat_map(|part| part.split("\\t"))
        .flat_map(|part| part.split(|c: char| c.is_whitespace() || "\"{}[],:;\\".contains(c)))
        .filter(|word| !word.is_empty())
}

fn alike(one: &str, other: &str) -> bool {
    let (one, other): (HashSet<_>, HashSet<_>) = (words(one).collect(), words(other).collect());
    let shared = one.intersection(&other).count();
    one == other || 200 * shared >= ALIKE * (one.len() + other.len())
}

/// Times, line numbers and addresses differ between two runs of one failure.
fn same_problem(one: &str, other: &str) -> bool {
    fn folded(text: &str) -> impl Iterator<Item = char> {
        let mut start = text.len().saturating_sub(TAIL);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let mut digit = false;
        text[start..].chars().filter_map(move |c| {
            let again = std::mem::replace(&mut digit, c.is_ascii_digit());
            match (digit, again) {
                (true, true) => None,
                (true, false) => Some('0'),
                _ => (!c.is_whitespace()).then_some(c),
            }
        })
    }
    one == other || folded(one).eq(folded(other))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Outcome::{Blocked, Done, Failed};

    const TEST: &str = r#"{"command":"cargo test -p engine --lib"}"#;
    const BROKEN: &str = "assertion failed at src/lib.rs:10 in 0.31s";

    type Step = (&'static str, &'static str, Outcome, &'static str);

    fn seen(steps: &[Step]) -> Option<Repeat<'static>> {
        let guards = WorkGuards {
            edits: |tool| tool == "edit",
            runs: |tool| tool == "shell",
            verify: false,
        };
        let rounds: Vec<_> = steps
            .iter()
            .zip(0..)
            .map(|(&(tool, args, how, text), seq)| Round {
                seq,
                calls: vec![Call {
                    tool,
                    args,
                    text,
                    how,
                }],
            })
            .collect();
        find(&rounds, &guards, |tool| match tool {
            "read" => Kind::Read,
            _ => Kind::Outward,
        })
    }

    fn sh(args: &'static str, how: Outcome, text: &'static str) -> Step {
        ("shell", args, how, text)
    }

    #[test]
    fn editing_and_testing_in_turns_is_not_a_repetition() {
        let mut steps = vec![];
        for args in ["a", "b", "c", "d", "e"] {
            steps.push(("edit", args, Done, "edited"));
            steps.push(sh(TEST, Failed, BROKEN));
            assert_eq!(seen(&steps), None);
        }
        // An edit through the shell or an installed package counts too.
        for fix in [
            r#"{"command":"sed -i s/a/b/ x"}"#,
            r#"{"command":"npm install"}"#,
        ] {
            let test = sh(TEST, Failed, BROKEN);
            assert_eq!(seen(&[test, test, sh(fix, Done, ""), test, test]), None);
        }
    }

    #[test]
    fn different_failures_of_one_tool_are_not_a_repetition() {
        let failures = [
            sh(r#"{"command":"cargo check"}"#, Failed, "error[E0308]"),
            sh(r#"{"command":"cargo fmt --check"}"#, Failed, "Diff in x"),
            sh(r#"{"command":"grep -r absent src"}"#, Failed, ""),
        ];
        assert_eq!(seen(&failures), None);
        // The same command, but each run gets further.
        let moving = ["error in a", "error in b", "error in c"];
        assert_eq!(seen(&moving.map(|text| sh(TEST, Failed, text))), None);
    }

    #[test]
    fn one_failure_repeats_across_spacing_numbers_and_looks() {
        let again = [
            sh(TEST, Failed, BROKEN),
            ("read", "src/lib.rs", Done, "text"),
            sh(r#"{"command":"cat src/lib.rs"}"#, Done, "text"),
            sh(
                r#"{"command": "cargo  test -p engine --lib"}"#,
                Failed,
                "assertion failed at src/lib.rs:12 in 0.4s",
            ),
            sh(TEST, Failed, BROKEN),
        ];
        assert_eq!(seen(&again[..4]), None);
        assert_eq!(seen(&again), Some(Repeat::Failure("shell")));
        let near = [
            r#"{"command":"cd /work && cargo test -p engine --test all -- one --nocapture"}"#,
            r#"{"command":"cd /work && cargo test -p engine --test all -- two --nocapture"}"#,
            r#"{"command":"cd /work && cargo test -p engine --test all -- six --nocapture"}"#,
        ];
        let near = near.map(|args| sh(args, Failed, "linker `cc` not found"));
        assert_eq!(seen(&near), Some(Repeat::Failure("shell")));
        // It worked in between.
        let test = sh(TEST, Failed, BROKEN);
        assert_eq!(seen(&[test, test, sh(TEST, Done, "ok"), test]), None);
    }

    #[test]
    fn two_and_three_step_cycles_are_noticed_even_with_edits() {
        let there = ("edit", "a to b", Done, "edited");
        let back = ("edit", "b to a", Done, "edited");
        let test = sh(TEST, Failed, BROKEN);
        let steps = [there, test, back].repeat(3);
        assert_eq!(seen(&steps[..8]), None);
        assert_eq!(seen(&steps), Some(Repeat::Cycle(3)));
        let reads = [("read", "a", Done, "x"), ("read", "b", Done, "y")].repeat(3);
        assert_eq!(seen(&reads), Some(Repeat::Cycle(2)));
        // A result that changes is news.
        let mut news = steps;
        news[8].3 = "edited differently";
        assert_eq!(seen(&news), None);
    }

    #[test]
    fn waiting_and_refusals_are_left_alone() {
        const WAIT: &str = r#"{"command":"sleep 30; gh pr checks 7"}"#;
        assert_eq!(seen(&[sh(WAIT, Failed, "pending"); 4]), None);
        let poll = [
            sh(r#"{"command":"sleep 30"}"#, Done, ""),
            sh(r#"{"command":"gh pr checks 7"}"#, Done, "pending"),
        ];
        assert_eq!(seen(&poll.repeat(3)), None);
        assert_eq!(seen(&[("read", "log", Done, "same"); 9]), None);
        assert_eq!(seen(&[("write", "x", Blocked, "no"); 9]), None);
    }
}
