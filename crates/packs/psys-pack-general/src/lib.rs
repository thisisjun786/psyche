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

macro_rules! scenarios {
    ($($id:literal),+ $(,)?) => {
        &[$(($id, include_str!(concat!("../scenarios/", $id, ".yaml")))),+]
    };
}

const fn skill(name: &'static str, page: &'static [u8], open: Open) -> Skill {
    Skill {
        name,
        page,
        files: &[],
        open,
    }
}

/// A skill with the check that its page tells a run to start.
macro_rules! checked {
    ($skill:literal) => {
        Skill {
            name: $skill,
            page: page!($skill),
            files: &[(
                "scripts/check.mjs",
                include_bytes!(concat!("../skills/", $skill, "/scripts/check.mjs")),
            )],
            open: Open::OnRequest,
        }
    };
}

/// The pack itself. A product names it `general`.
pub static PACK: Pack = Pack {
    name: "general",
    skills: &[
        skill("factchk", page!("factchk"), Open::Catalog),
        checked!("browser-record"),
        skill("browser-work", page!("browser-work"), Open::OnRequest),
        skill("computer-work", page!("computer-work"), Open::OnRequest),
        skill("research-report", page!("research-report"), Open::OnRequest),
        checked!("sourcechk"),
    ],
    kits: &[
        kit!("browser", "working.md"),
        kit!("image"),
        kit!("research", "working.md"),
        kit!("timetable"),
        kit!("transcribe"),
    ],
    scenarios: scenarios![
        "book-korail-train",
        "compare-contract-revisions",
        "compare-household-goods",
    ],
    retired: include_str!("../scenarios/retired.txt"),
};
