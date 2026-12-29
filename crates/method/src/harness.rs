//! The skills a person at a terminal can ask for by name. The release carries
//! their text, so a host needs no other files, program or network. A catalog
//! never lists them, and a model cannot select them.

/// The doors into work: find out, firm up, finish, fact-check. A host can
/// give each its own command.
pub const DOORS: [&str; 4] = ["fw", "fu", "fg", "fc"];

pub(crate) struct Bundled {
    pub name: &'static str,
    /// The work kit whose manifest must also offer the skill on request.
    pub kit: Option<(&'static str, &'static str)>,
    pub page: &'static [u8],
    pub files: &'static [(&'static str, &'static [u8])],
}

const CODE: Option<(&str, &str)> = Some(("code", include_str!("../kits/code/manifest.yaml")));
const DESIGN_MAP: Option<(&str, &str)> = Some((
    "design-map",
    include_str!("../kits/design-map/manifest.yaml"),
));

macro_rules! bundled {
    ($($name:literal $(from $kit:ident)? $(with $files:ident)?;)+) => {
        &[$(Bundled {
            name: $name,
            kit: bundled!(@kit $($kit)?),
            page: include_bytes!(concat!("../skills/", $name, "/SKILL.md")),
            files: bundled!(@files $($files)?),
        }),+]
    };
    (@kit) => { None };
    (@kit $kit:ident) => { $kit };
    (@files) => { &[] };
    (@files $files:ident) => { $files };
}

macro_rules! playbooks {
    ($($name:literal)+) => {
        &[$((
            concat!("playbooks/", $name, ".md"),
            include_bytes!(concat!("../skills/follow-playbook/playbooks/", $name, ".md")).as_slice(),
        )),+]
    };
}

const PLAYBOOKS: &[(&str, &[u8])] = playbooks![
    "authoring-a-skill" "autonomous-run" "babysit" "bug-fix" "eval" "feature" "hillclimb"
    "investigation" "multi-phase-plan" "opening-a-pr" "pause-safely" "perf-issue" "prototype"
    "refactoring" "runtime-forensics" "session-pickup" "shipping" "trace-forensics" "visual-parity"
];

/// `aim` and `tdd` are published in every catalog instead.
pub(crate) const BUNDLED: &[Bundled] = bundled![
    "arena" from CODE;
    "backprop";
    "blast-radius";
    "clean-v0";
    "cook";
    "debloat";
    "demock";
    "design-dialogue" from DESIGN_MAP;
    "devkit" with PLAYBOOKS;
    "evalcheck";
    "fc";
    "fg";
    "fu";
    "fw";
    "interrogate" from CODE;
    "readback";
    "redteam";
    "swarm" from CODE;
    "teach";
    "trim";
    "verdict";
    "why";
];

pub(crate) fn find(name: &str) -> Option<&'static Bundled> {
    BUNDLED.iter().find(|skill| skill.name == name)
}
