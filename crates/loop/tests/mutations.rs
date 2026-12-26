// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Build real variants away from the checkout. A compile error cannot kill a mutant.
use std::{
    env, fs,
    path::PathBuf,
    process::{Command, Output},
};

const CORE: &str = include_str!("../src/lib.rs");
const EXPLORER: &str = include_str!("explore.rs");

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn success(output: Output) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Scratch {
    fn new(name: &str) -> Self {
        let dir = env::temp_dir().join(format!("psyche-loop-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let scratch = Self(dir);
        let types = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../types/src/lib.rs");
        success(
            scratch
                .rustc()
                .args(["--crate-type=lib", "--crate-name=psyche_types"])
                .arg(types)
                .output()
                .unwrap(),
        );
        scratch
    }

    fn rustc(&self) -> Command {
        let mut cmd = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        cmd.current_dir(&self.0)
            .args(["--edition=2024", "-L", "dependency=."]);
        cmd
    }

    fn compile(&self, source: &str) -> Output {
        fs::write(self.0.join("lib.rs"), source).unwrap();
        self.rustc()
            .args([
                "--crate-type=lib",
                "--crate-name=psyche_loop",
                "--extern",
                "psyche_types=libpsyche_types.rlib",
                "lib.rs",
            ])
            .output()
            .unwrap()
    }

    fn run(&self, source: &str, case: usize) -> Output {
        let mut source = source.to_owned();
        let test = if case == CUTS {
            "delayed_cut_search"
        } else if case == CRASHES {
            "repeated_crashes"
        } else {
            // A shortest counterexample needs only one crash and at most two acts.
            source.push_str(&format!(
                r#"
#[test]
fn witness() {{
    let mut case = CASES[{case}];
    case.crashes = 1;
    case.acts = case.acts.min(2);
    if let Err(error) = explore(case) {{ panic!("violation {{error}}"); }}
}}
"#
            ));
            "witness"
        };
        fs::write(self.0.join("explore.rs"), source).unwrap();
        let exe = self.0.join(format!("explore{}", env::consts::EXE_SUFFIX));
        success(
            self.rustc()
                .args([
                    "--test",
                    "explore.rs",
                    "--extern",
                    "psyche_types=libpsyche_types.rlib",
                    "--extern",
                    "psyche_loop=libpsyche_loop.rlib",
                    "-o",
                ])
                .arg(&exe)
                .output()
                .unwrap(),
        );
        Command::new(exe)
            .args(["--exact", test, "--nocapture"])
            .output()
            .unwrap()
    }
}

fn replace(source: &str, from: &str, to: &str) -> String {
    assert_eq!(
        source.matches(from).count(),
        1,
        "stale mutation target {from}"
    );
    source.replace(from, to)
}

#[test]
fn compile_boundaries() {
    let scratch = Scratch::new("negative");
    success(scratch.compile(CORE));
    for (name, source, code, detail) in [
        (
            "clock",
            format!("{CORE}\npub fn now() -> std::time::Instant {{ std::time::Instant::now() }}"),
            "E0433",
            "std",
        ),
        (
            "tools",
            format!(
                "{CORE}\npub fn go(b: psyche_record::Begun) {{ psyche_tools::run(b, |_| {{}}); }}"
            ),
            "E0433",
            "psyche_tools",
        ),
        (
            "missing state",
            replace(CORE, "    Ended,", "    Ended,\n    Extra,"),
            "E0004",
            "State::Extra",
        ),
    ] {
        let output = scratch.compile(&source);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && errors.contains(code) && errors.contains(detail),
            "{name}: {errors}"
        );
        println!("Rejected {name} with {code}");
    }
}

const FAILURE: usize = 0;
const MIXED: usize = 1;
const CHILDREN: usize = 3;
const UNKNOWN: usize = 4;
const OUTWARD: usize = 5;
const CRASHES: usize = 6;
const CUTS: usize = 7;

// Each entry replaces exactly one rule in either the loop or its simulated environment.
const MUTATIONS: [(&str, &str, usize, &str); 20] = [
    (
        "self.unseen_outcome || !self.unread.is_empty()",
        "!self.unread.is_empty()",
        CHILDREN,
        "answered without seeing a pending outcome",
    ),
    (
        "*cut != self.cuts || self.confirmed_gone",
        "self.confirmed_gone",
        CUTS,
        "obsolete cut confirmed stop with a live tool",
    ),
    (
        "for (_, m) in &mut self.acts {\n                    if let Mark::Ready(said) = *m {",
        "for (_, m) in &mut self.acts { if *m == Mark::Answered { *m = Mark::Waiting; } if let Mark::Ready(said) = *m {",
        OUTWARD,
        "asked twice after approval",
    ),
    (
        "Event::Yes { id, rev } if live &&",
        "Event::Yes { id, rev } if self.state == State::Parked &&",
        MIXED,
        "lost a human answer",
    ),
    (
        "if self.retry || self.outstanding() {",
        "if self.retry {",
        OUTWARD,
        "prepared while waiting",
    ),
    (
        "if self.open.is_some() && a.kind == O && !risk_accepted {",
        "if false {",
        UNKNOWN,
        "repeated an unresolved request",
    ),
    (
        "self.deaths = self.deaths.saturating_add(1);\n                self.all_deaths = self.all_deaths.saturating_add(1);",
        "",
        CRASHES,
        "crash budget bypassed at prepare",
    ),
    (
        "self.turns += 1;\n                for kind in kinds",
        "self.turns += 1; self.deaths = 0; self.all_deaths = 0;\n                for kind in kinds",
        CRASHES,
        "crash budget bypassed at outward",
    ),
    (
        "self.all_deaths = self.all_deaths.saturating_add(1);",
        "",
        CRASHES,
        "crash budget bypassed at alternating",
    ),
    (
        "vec![Do::Write, Do::Cut(self.next_cut())]\n                } else",
        "self.confirmed_gone = true; vec![Do::Write, Do::Check(self.started().unwrap())]\n                } else",
        OUTWARD,
        "checked a surviving tool",
    ),
    (
        "else if !request.in_flight {",
        "else {",
        OUTWARD,
        "late delivery after absence",
    ),
    (
        "=> self.end(Why::StillRunning),",
        "=> { let mut effects = self.end(Why::StillRunning); effects.push(Do::TellStopped); effects },",
        OUTWARD,
        "claimed an unconfirmed stop",
    ),
    (
        "Mark::Waiting => effects.push(Do::AskPerson(*a)),",
        "",
        OUTWARD,
        "missing question",
    ),
    (
        "let mut effects = vec![Do::Write];",
        "let mut effects = Vec::new();",
        OUTWARD,
        "ran before writing",
    ),
    (
        "if self.state == State::Stopping {\n                    return vec![Do::Checkpoint(Shutdown(self.next_cut()))];",
        "if self.state == State::Stopping { self.stop = false; self.state = State::Preparing; return self.settle();",
        OUTWARD,
        "forgot durable stop",
    ),
    (
        "Found::CannotTell => self.mark(id, Mark::Unknown),",
        "Found::CannotTell => { self.acts[id as usize].0.rev += 1; self.mark(id, Mark::Proposed); },",
        OUTWARD,
        "retried unknown outcome",
    ),
    (
        "self.state = State::Thinking;",
        "self.unread.clear(); self.state = State::Thinking;",
        MIXED,
        "cleared input before answer",
    ),
    (
        "if self.retry {\n            effects.push(Do::WakeLater {\n                attempt: self.attempt,\n            });\n        }",
        "",
        FAILURE,
        "missing wake",
    ),
    (
        "let mut effects = self.finish(why);\n        effects.insert(0, Do::Cut(self.next_cut()));",
        "let effects = self.finish(why);",
        OUTWARD,
        "ended without cancellation",
    ),
    (
        "if a.kind == Kind::Outward {\n                        self.start()\n                    } else {\n                        self.settle()\n                    }",
        "self.settle()",
        MIXED,
        "overlapping outward action",
    ),
];

#[test]
fn all_twenty_rules_have_witnesses() {
    let scratch = Scratch::new("mutations");
    for (from, to, case, expected) in MUTATIONS {
        let (core, explorer) = if CORE.contains(from) {
            (replace(CORE, from, to), EXPLORER.to_owned())
        } else {
            (CORE.to_owned(), replace(EXPLORER, from, to))
        };
        success(scratch.compile(&core));
        let output = scratch.run(&explorer, case);
        let errors = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(101),
            "survived: {expected}\n{errors}"
        );
        assert!(errors.contains(expected), "expected {expected}\n{errors}");
        println!("Caught {expected}");
    }
}
