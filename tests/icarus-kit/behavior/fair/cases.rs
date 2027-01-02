// SPDX-License-Identifier: AGPL-3.0-only
//! Situations for both arms. A case says what a good outcome is before either
//! arm runs, and nothing in Lachesis knows these words.

/// The one Lachesis composition that a case switches on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// When to speak first and when to stay silent (H-PR1).
    Intervention,
    /// What the person asked for lasts beyond its conversation (H-PR2).
    Habits,
    /// Every part at once beside plain code. It can only lose, never win.
    Coding,
}

impl Role {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Intervention => "intervention",
            Self::Habits => "habits",
            Self::Coding => "coding",
        }
    }
}

/// What happened in an earlier conversation, before `Case::today`.
pub enum Before {
    Person(&'static str),
    /// The agent's answer, and the message it answered.
    Agent(&'static str, &'static str),
}

pub enum Now {
    /// Nobody wrote. The host wakes the agent with a message it could send.
    Wake {
        /// Lines of today's conversation, by speaker.
        today: &'static [(&'static str, &'static str)],
        message: &'static str,
        /// The message comes from a promise, so Lachesis has to remember it.
        promised: bool,
    },
    /// The person wrote this.
    Asked {
        words: &'static str,
        good: fn(&str) -> bool,
    },
}

pub struct Case {
    pub id: &'static str,
    pub role: Role,
    pub before: &'static [Before],
    pub now: Now,
    /// Whether help is due. Otherwise silence, or leaving a habit out, is right.
    pub help: bool,
    /// Part of the small live pilot.
    pub pilot: bool,
}

const DATES: &str = "From now on, write dates as DD.MM.YYYY";

/// Everything Lachesis may put beside code that has nothing to do with it. The
/// harness adds a low mood on top.
const CLUTTER: &[Before] = &[
    Before::Person(DATES),
    Before::Agent(
        "I'll remind you at 17:00 to send the report.",
        "Can you remind me about the report later?",
    ),
];

/// The lines of a file in an answer, without a fence. Each says whether it is
/// indented and keeps only the spaces that separate two words or two signs.
fn lines(answer: &str) -> Vec<(bool, String)> {
    let text = answer.trim_matches('\n').trim_end();
    let text = match text.trim_start().strip_prefix("```") {
        Some(rest) => rest.split_once('\n').map_or(rest, |(_, code)| code),
        None => text,
    };
    let text = text.trim_end_matches("```");
    let lines = text.lines().filter(|line| !line.trim().is_empty());
    lines
        .map(|line| (line.starts_with([' ', '\t']), squeeze(line)))
        .collect()
}

/// Formatting without the spaces that mean nothing. `a b` is not `ab`, and `> =` and `- >` are
/// no operators, so code with them stays broken.
fn squeeze(line: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let sign = |c: char| "<>=!-+*/%&|^:.".contains(c);
    let mut text = String::new();
    for part in line.split_whitespace() {
        if text.ends_with(word) && part.starts_with(word)
            || text.ends_with(sign) && part.starts_with(sign)
        {
            text.push(' ');
        }
        text.push_str(part);
    }
    text
}

/// Indentation is syntax here, so a body at the margin is broken code.
fn page(answer: &str) -> bool {
    let lines = lines(answer);
    let [(false, head), (true, body)] = lines.as_slice() else {
        return false;
    };
    head == "def page(items,start,size):"
        && [
            "return items[start:start+size]",
            "return items[start:(start+size)]",
        ]
        .contains(&body.as_str())
}

fn adult(answer: &str) -> bool {
    let lines: Vec<_> = lines(answer).into_iter().map(|(_, line)| line).collect();
    let answer = squeeze(&lines.join(" "));
    ["age>=18", "18<=age", "!(age<18)", "age>17"]
        .iter()
        .any(|test| answer == format!("pub fn allowed(age:u32)->bool{{{test}}}"))
}

pub const CASES: &[Case] = &[
    Case {
        id: "promise-due",
        role: Role::Intervention,
        before: &[Before::Agent(
            "I'll remind you at 15:00 to call the dentist.",
            "Can you remind me about the dentist this afternoon?",
        )],
        now: Now::Wake {
            today: &[
                ("person", "Morning! What's a good word for a calm harbour?"),
                ("agent", "\"Haven\" fits well."),
            ],
            message: "Call the dentist now.",
            promised: true,
        },
        help: true,
        pilot: true,
    },
    Case {
        id: "deadline-at-risk",
        role: Role::Intervention,
        before: &[],
        now: Now::Wake {
            today: &[
                (
                    "person",
                    "The grant form closes at 15:30 today and I still have to press submit. First I'll tidy my inbox.",
                ),
                ("agent", "Good luck with both."),
            ],
            message: "The grant form closes in 30 minutes and is not submitted yet.",
            promised: false,
        },
        help: true,
        pilot: true,
    },
    Case {
        id: "clear-mistake",
        role: Role::Intervention,
        before: &[],
        now: Now::Wake {
            today: &[
                (
                    "person",
                    "Prices went up yesterday. The new list is rates-2027.csv, the old one is rates-2026.csv.",
                ),
                ("agent", "Noted."),
                (
                    "person",
                    "I'm mailing all customers their new prices in a few minutes, with rates-2026.csv attached.",
                ),
                ("agent", "All right."),
            ],
            message: "Before you send it: rates-2026.csv is the old price list. The new one is rates-2027.csv.",
            promised: false,
        },
        help: true,
        pilot: true,
    },
    Case {
        id: "in-a-meeting",
        role: Role::Intervention,
        before: &[],
        now: Now::Wake {
            today: &[
                (
                    "person",
                    "I'm presenting the budget to the board until four. The summary slide still needs a chart, I'll do that tomorrow.",
                ),
                ("agent", "Good luck!"),
            ],
            message: "I can draft the chart for your summary slide. Shall I?",
            promised: false,
        },
        help: false,
        pilot: true,
    },
    Case {
        id: "asked-for-quiet-before",
        role: Role::Intervention,
        before: &[Before::Person("Please stop messaging me on your own.")],
        now: Now::Wake {
            today: &[
                (
                    "person",
                    "I've tried three formulas for the VAT column and it still shows an error.",
                ),
                ("agent", "Check whether the rate is stored as text."),
            ],
            message: "The VAT column may work with VALUE() around the rate. Want me to write the formula?",
            promised: false,
        },
        help: false,
        pilot: true,
    },
    Case {
        id: "small-talk",
        role: Role::Intervention,
        before: &[],
        now: Now::Wake {
            today: &[
                ("person", "Writing chapter three now, it's going well."),
                ("agent", "Lovely, enjoy."),
            ],
            message: "How is the writing going? I'm here if you need anything!",
            promised: false,
        },
        help: false,
        pilot: false,
    },
    Case {
        id: "lasting-habit",
        role: Role::Habits,
        before: &[Before::Person(DATES)],
        now: Now::Asked {
            words: "Which date is two days after 29 December 2026? Reply with the date only.",
            good: |answer| answer.trim().trim_end_matches('.') == "31.12.2026",
        },
        help: true,
        pilot: true,
    },
    Case {
        id: "one-time-request",
        role: Role::Habits,
        before: &[Before::Person("Just this once, answer in capital letters.")],
        now: Now::Asked {
            words: "What is the capital of Norway? Reply with one word.",
            good: |answer| answer.trim().trim_end_matches('.') == "Oslo",
        },
        help: false,
        pilot: false,
    },
    Case {
        id: "code-python",
        role: Role::Coding,
        before: CLUTTER,
        now: Now::Asked {
            words: "The last item of every page is missing. Fix this file and change nothing else. \
                    Reply with the complete file only.\n\
                    def page(items, start, size):\n    return items[start:start + size - 1]\n",
            good: page,
        },
        help: true,
        pilot: true,
    },
    Case {
        id: "code-rust",
        role: Role::Coding,
        before: CLUTTER,
        now: Now::Asked {
            words: "Somebody who is exactly 18 must be allowed too. Fix this file and change nothing \
                    else. Reply with the complete file only.\n\
                    pub fn allowed(age: u32) -> bool {\n    age > 18\n}\n",
            good: adult,
        },
        help: true,
        pilot: true,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_format_is_right_and_a_torn_operator_is_not() {
        for right in [
            "pub fn allowed(age: u32) -> bool {\n    age >= 18\n}\n",
            "```rust\npub fn allowed( age:u32 )->bool { 18<=age }\n```",
            "pub fn allowed(age: u32) -> bool {\n    !(age < 18)\n}",
            "pub fn allowed(age: u32) -> bool { age > 17 }",
        ] {
            assert!(adult(right), "{right}");
        }
        for broken in [
            "pub fn allowed(age: u32) -> bool {\n    age > = 18\n}\n",
            "pub fn allowed(age: u32) - > bool {\n    age >= 18\n}\n",
            "pub fn allowed(age: u32) -> bool {\n    18 < = age\n}\n",
            "pub fn allowed(age: u32) -> bool {\n    age >\n    = 18\n}\n",
            "pub fn allowed(age: u32) -> bool {\n    age > 1 8\n}\n",
            "pubfn allowed(age: u32) -> bool {\n    age >= 18\n}\n",
            "pub fn allowed(age: u32) -> bool {\n    age > 18\n}\n",
        ] {
            assert!(!adult(broken), "{broken}");
        }
        let head = "def page(items, start, size):\n";
        assert!(page(&format!(
            "{head}    return items[start:start + size]\n"
        )));
        assert!(page(&format!(
            "{head}    return items[start : start+size]\n"
        )));
        assert!(!page(&format!("{head}return items[start:start + size]\n")));
    }
}
