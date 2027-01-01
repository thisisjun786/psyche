// SPDX-License-Identifier: AGPL-3.0-only
//! Notice work that goes in circles. A failure only counts as repeated when the
//! same tool got much the same arguments, met the same problem and nothing
//! changed in between, so editing and testing in turns is never a repetition.
//! The result is only a note. It stops no call and no run.
use super::{Effect, FAILURES, Kind, Outcome, WorkGuards, effect};
use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
};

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
    /// Nothing worked while different calls met one underlying error.
    SameError,
    /// This many steps, over and over.
    Cycle(usize),
}

impl Repeat<'_> {
    pub fn text(&self) -> String {
        match self {
            Self::Failure(tool) => format!(
                "The {tool} tool failed {FAILURES} times with the same problem, and nothing changed in between. Unless you are waiting for something outside, find the cause and try a different approach."
            ),
            Self::SameError => format!(
                "The last {FAILURES} attempts differed, but all failed with the same underlying error. Another variation will likely fail the same way. Unless you are waiting for something outside, fix the cause, use another strategy, or report the blocker."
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
    if same_error(rounds) {
        return Some(Repeat::SameError);
    }
    (2..=CYCLE)
        .find(|&steps| cycles(rounds, steps))
        .map(Repeat::Cycle)
}

/// Whether nothing worked in the last rounds and each of them met one error,
/// whatever the calls were. Any success in between starts the count again.
fn same_error(rounds: &[Round<'_>]) -> bool {
    let Some(start) = rounds.len().checked_sub(FAILURES as usize) else {
        return false;
    };
    let recent = &rounds[start..];
    if recent.iter().any(|round| {
        let stuck = |call: &Call<'_>| call.failed() && !call.waits();
        !round.calls.iter().all(stuck)
    }) {
        return false;
    }
    let (last, earlier) = recent.split_last().expect("three rounds");
    last.calls
        .iter()
        .map(|call| signature(call.text))
        .any(|error| {
            !error.is_empty()
                && earlier
                    .iter()
                    .all(|round| round.calls.iter().any(|c| signature(c.text) == error))
        })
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
        self.tool == other.tool && words(&self.acts()).eq(words(&other.acts()))
    }

    fn repeats(&self, other: &Self) -> bool {
        self.failed()
            && self.tool == other.tool
            && alike(&self.acts(), &other.acts())
            && same_problem(self.text, other.text)
    }

    /// The arguments without what the caller wants to read in the result. Only
    /// a tool that looks for it does something else with other words.
    fn acts(&self) -> Cow<'_, str> {
        if !matches!(self.tool, "shell" | "grep") {
            return Cow::Borrowed(self.args);
        }
        let fields = serde_json::from_str::<serde_json::Map<_, _>>(self.args);
        let Some(mut fields) = fields.ok().filter(|f| f.contains_key("about")) else {
            return Cow::Borrowed(self.args);
        };
        fields.remove("about");
        Cow::Owned(serde_json::Value::Object(fields).to_string())
    }

    /// Whether this success may have changed what a failed call depends on.
    fn changed(&self, guards: &WorkGuards, classify: fn(&str) -> Kind) -> bool {
        if (guards.edits)(self.tool) {
            return true;
        }
        if (guards.runs)(self.tool) {
            return effect(&self.acts()) != Effect::Look;
        }
        classify(self.tool) != Kind::Read
    }

    /// `sleep 60; gh pr checks` waits on purpose.
    fn waits(&self) -> bool {
        self.tool == crate::live::tasks::OUTPUT || words(self.args).any(|word| word == "sleep")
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

/// Words that mark the line of an output which names the problem.
const ERRORS: &[&str] = &[
    "error",
    "fail",
    "denied",
    "not permitted",
    "not found",
    "no such",
    "cannot",
    "can't",
    "could not",
    "couldn't",
    "unable to",
    "refused",
    "timed out",
    "time limit",
    "panicked",
    "fatal",
    "exception",
    "invalid",
    "unavailable",
    "missing",
];

/// The lines that name the problem, without what differs between two runs of
/// it: numbers, identifiers and paths of temporary files. Other paths stay,
/// since missing one file is not the same problem as missing another.
fn signature(text: &str) -> BTreeSet<String> {
    let one = |line: &str| {
        let words: Vec<_> = line.split_whitespace().map(stable).collect();
        words.join(" ")
    };
    // The worker adds an exit status to every failed command.
    let mut lines = tail(text).lines().filter(|line| {
        let line = line.trim_start();
        !line.is_empty() && !line.starts_with("[exit status:")
    });
    let named = |line: &&str| {
        let line = line.to_lowercase();
        ERRORS.iter().any(|word| line.contains(word))
    };
    let named: BTreeSet<_> = lines.clone().filter(named).map(one).collect();
    if named.is_empty() {
        // A crash often ends with words of its own.
        return lines.next_back().map(one).into_iter().collect();
    }
    named
}

/// One word of an error without its volatile part.
fn stable(word: &str) -> String {
    const EDGES: &[char] = &['"', '\'', '`', '(', ')', '[', ']', ',', ':', ';', '.', '='];
    let bare = word.trim_matches(EDGES);
    if ["/tmp/", "/var/tmp/", "/private/tmp/", "/var/folders/"]
        .iter()
        .any(|root| word.contains(root))
    {
        return "<temp>".into();
    }
    // A hash or an address, never a word that happens to use only a to f.
    let hex = bare.strip_prefix("0x").unwrap_or(bare);
    if hex.len() >= 7
        && hex.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        && hex.bytes().any(|b| b.is_ascii_digit())
    {
        return "<id>".into();
    }
    let mut digit = false;
    word.chars()
        .filter_map(|c| {
            let again = std::mem::replace(&mut digit, c.is_ascii_digit());
            match (digit, again) {
                (true, true) => None,
                (true, false) => Some('0'),
                _ => Some(c),
            }
        })
        .collect()
}

fn tail(text: &str) -> &str {
    let mut start = text.len().saturating_sub(TAIL);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

/// Times, line numbers and addresses differ between two runs of one failure.
fn same_problem(one: &str, other: &str) -> bool {
    fn folded(text: &str) -> impl Iterator<Item = char> {
        let mut digit = false;
        tail(text).chars().filter_map(move |c| {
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
        // Another wish for the output is the same call.
        let wishes = [
            TEST,
            r#"{"command":"cargo test -p engine --lib","about":"which assertion broke in the lexer and why"}"#,
            r#"{"command":"cargo test -p engine --lib","about":"the first line of any panic"}"#,
        ];
        let wishes = wishes.map(|args| sh(args, Failed, BROKEN));
        assert_eq!(seen(&wishes), Some(Repeat::Failure("shell")));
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

    const SANDBOX: &str = "sandbox initialization failed: Operation not permitted";

    #[test]
    fn different_commands_that_meet_one_error_are_noticed() {
        let blocked = [
            sh(r#"{"command":"cargo test"}"#, Failed, SANDBOX),
            sh(
                r#"{"command":"ls -la","timeout":5}"#,
                Failed,
                "2027-01-01T10:00:01Z pid 812 sandbox initialization failed: Operation not permitted\n[exit status: 1]",
            ),
            sh(
                r#"{"command":"python3 x.py"}"#,
                Failed,
                "2027-01-01T10:02:44Z pid 9311 sandbox initialization failed: Operation not permitted\n[exit status: 71]",
            ),
            sh(
                r#"{"command":"env true"}"#,
                Failed,
                "2027-01-02T01:00:09Z pid 4 sandbox initialization failed: Operation not permitted\n[exit status: 1]",
            ),
        ];
        assert_eq!(seen(&blocked[1..3]), None);
        assert_eq!(seen(&blocked[1..]), Some(Repeat::SameError));
        // Another tool that meets the same wall counts too.
        let mixed = [
            sh("a", Failed, SANDBOX),
            ("write", "b", Failed, SANDBOX),
            sh("c", Failed, SANDBOX),
        ];
        assert_eq!(seen(&mixed), Some(Repeat::SameError));
        // Temporary names and hashes differ between attempts.
        let temp = [
            sh("a", Failed, "error: cannot open '/tmp/tmp.aXb/x.sock'"),
            sh("b", Failed, "error: cannot open '/tmp/tmp.Qrs/x.sock'"),
            sh("c", Failed, "error: cannot open '/tmp/tmp.0zz/y.sock'"),
        ];
        assert_eq!(seen(&temp), Some(Repeat::SameError));
    }

    #[test]
    fn a_crash_without_a_known_word_is_still_one_error() {
        let calls = [
            sh(
                "a",
                Failed,
                "up in 7 ms\nSegmentation fault (core dumped)\n[exit status: 139]",
            ),
            sh(
                "b",
                Failed,
                "up in 12 ms\nSegmentation fault (core dumped)\n[exit status: 139]",
            ),
            sh(
                "c",
                Failed,
                "Segmentation fault (core dumped)\n[exit status: 139]",
            ),
        ];
        assert_eq!(seen(&calls), Some(Repeat::SameError));
    }

    #[test]
    fn progress_and_different_problems_start_the_count_again() {
        let wall = |args| sh(args, Failed, SANDBOX);
        // Any success at all, even a look at a file.
        let looked = ("read", "a", Done, "text");
        assert_eq!(seen(&[wall("a"), wall("b"), looked, wall("c")]), None);
        // Searching for a file is not one problem.
        let missing = [
            sh("cat a", Failed, "cat: src/a.rs: No such file or directory"),
            sh("cat b", Failed, "cat: src/b.rs: No such file or directory"),
            sh("cat c", Failed, "cat: src/c.rs: No such file or directory"),
        ];
        assert_eq!(seen(&missing), None);
        // One error of several is gone, so the work moves on.
        let fewer = [
            sh("a", Failed, "error: no field x\nerror: no field y"),
            sh("b", Failed, "error: no field y"),
            sh("c", Failed, "error: no field z"),
        ];
        assert_eq!(seen(&fewer), None);
        // A failure that names no problem proves nothing.
        assert_eq!(
            seen(&["a", "b", "c"].map(|args| sh(args, Failed, "\n[exit status: 1]"))),
            None
        );
    }
}
