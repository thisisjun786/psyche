// SPDX-License-Identifier: AGPL-3.0-only
#![forbid(unsafe_code)]
#![doc = include_str!("../README.md")]

use psys_method::pack::{Kit, Open, Pack, Skill};

macro_rules! page {
    ($skill:literal) => {
        include_bytes!(concat!("../skills/", $skill, "/SKILL.md"))
    };
}

macro_rules! kit {
    ($kind:literal $(, $page:literal)*) => {
        Kit {
            kind: $kind,
            manifest: include_str!(concat!("../kits/", $kind, "/manifest.yaml")),
            pages: &[$(($page, include_str!(concat!("../kits/", $kind, "/", $page)))),*],
        }
    };
}

macro_rules! playbooks {
    ($($name:literal),+ $(,)?) => {
        &[$((
            concat!("playbooks/", $name, ".md"),
            include_bytes!(concat!("../skills/follow-playbook/playbooks/", $name, ".md")),
        )),+]
    };
}

/// The pages that `devkit` points to.
const PLAYBOOKS: &[(&str, &[u8])] = playbooks![
    "authoring-a-skill",
    "autonomous-run",
    "babysit",
    "bug-fix",
    "eval",
    "feature",
    "hillclimb",
    "investigation",
    "multi-phase-plan",
    "opening-a-pr",
    "pause-safely",
    "perf-issue",
    "prototype",
    "refactoring",
    "runtime-forensics",
    "session-pickup",
    "shipping",
    "trace-forensics",
    "visual-parity"
];

const fn skill(name: &'static str, page: &'static [u8], open: Open) -> Skill {
    Skill {
        name,
        page,
        files: &[],
        open,
    }
}

const SKILLS: &[Skill] = &[
    skill("aim", page!("aim"), Open::Catalog),
    Skill {
        name: "tdd",
        page: page!("tdd"),
        files: &[("steps.yaml", include_bytes!("../skills/tdd/steps.yaml"))],
        open: Open::Catalog,
    },
    skill("arena", page!("arena"), Open::OnRequestFrom("code")),
    skill("backprop", page!("backprop"), Open::OnRequest),
    skill("blast-radius", page!("blast-radius"), Open::OnRequest),
    skill("clean-v0", page!("clean-v0"), Open::OnRequest),
    skill("cook", page!("cook"), Open::OnRequest),
    skill("debloat", page!("debloat"), Open::OnRequest),
    skill("demock", page!("demock"), Open::OnRequest),
    skill("dc", page!("dc"), Open::OnRequest),
    skill(
        "design-dialogue",
        page!("design-dialogue"),
        Open::OnRequestFrom("design-map"),
    ),
    Skill {
        name: "devkit",
        page: page!("devkit"),
        files: PLAYBOOKS,
        open: Open::OnRequest,
    },
    skill("dg", page!("dg"), Open::OnRequest),
    skill("du", page!("du"), Open::OnRequest),
    skill("dw", page!("dw"), Open::OnRequest),
    skill("evalcheck", page!("evalcheck"), Open::OnRequest),
    skill(
        "interrogate",
        page!("interrogate"),
        Open::OnRequestFrom("code"),
    ),
    skill("readback", page!("readback"), Open::OnRequest),
    skill("redteam", page!("redteam"), Open::OnRequest),
    skill("swarm", page!("swarm"), Open::OnRequestFrom("code")),
    skill("teach", page!("teach"), Open::OnRequest),
    skill("trim", page!("trim"), Open::OnRequest),
    skill("verdict", page!("verdict"), Open::OnRequest),
    skill("why", page!("why"), Open::OnRequest),
];

/// The pack itself. A product names it `coding`.
pub static PACK: Pack = Pack {
    name: "coding",
    skills: SKILLS,
    kits: &[
        kit!("code", "working.md", "handoff.md"),
        kit!("design-map"),
        kit!("operations", "working.md"),
    ],
    scenarios: &[],
    retired: "",
};
