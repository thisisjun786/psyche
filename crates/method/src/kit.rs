//! Assemble a pinned method with a work kit. The core supplies evidence for
//! this run and retains all decisions about permissions and completion.

use std::collections::BTreeMap;

use crate::{Error, Pinned};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scenario<'a> {
    pub domain: &'a str,
    pub kind: &'a str,
}

#[derive(Clone, Copy, Debug)]
pub struct Playbook<'a> {
    pub advice: &'a [&'a str],
}

#[derive(Clone, Copy, Debug)]
pub struct Kit<'a> {
    pub id: &'a str,
    pub tools: &'a [&'a str],
    pub required: &'a [Check<'a>],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check<'a> {
    /// Shared check on the bytes of a named output.
    NonEmptyArtifact(&'a str),
    /// A decision made outside Larnax using this kit's own criteria.
    KitJudgment(&'a str),
}

impl<'a> Check<'a> {
    /// Requirements of a kit for one card of a design map. Name the kit after
    /// the card.
    pub fn of_card(done_when: &'a [String]) -> Vec<Self> {
        done_when.iter().map(|c| Self::KitJudgment(c)).collect()
    }
}

pub struct Assembly<'a> {
    scenario: Scenario<'a>,
    pub playbook: Playbook<'a>,
    pub kit: Kit<'a>,
    /// The method already selected and pinned by the caller.
    method: Pinned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Judgment {
    Passed,
    Failed,
}

pub struct Evidence<'a> {
    pub kit_id: &'a str,
    pub scenario: Scenario<'a>,
    pub artifacts: BTreeMap<&'a str, &'a [u8]>,
    pub judgments: BTreeMap<&'a str, Judgment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocker<'a> {
    Missing(Check<'a>),
    Failed(Check<'a>),
}

impl<'a> Assembly<'a> {
    pub fn new(
        scenario: Scenario<'a>,
        playbook: Playbook<'a>,
        kit: Kit<'a>,
        method: Pinned,
    ) -> Result<Self, Error> {
        if scenario.domain != method.domain() {
            return Err(Error::Invalid("method domain"));
        }
        if kit.id.trim().is_empty() || scenario.kind.trim().is_empty() {
            return Err(Error::Invalid("kit or scenario"));
        }
        Ok(Self {
            scenario,
            playbook,
            kit,
            method,
        })
    }

    pub fn method(&self) -> &Pinned {
        &self.method
    }

    pub fn scenario(&self) -> Scenario<'a> {
        self.scenario
    }

    /// Report unmet kit requirements in declaration order. Evidence from a
    /// different kind of work cannot satisfy even an identically named check.
    #[must_use]
    pub fn blockers(&self, evidence: &Evidence<'_>) -> Vec<Blocker<'a>> {
        let mut blockers = Vec::new();
        for &check in self.kit.required {
            let passed = match check {
                _ if evidence.scenario != self.scenario || evidence.kit_id != self.kit.id => None,
                Check::NonEmptyArtifact(name) => {
                    evidence.artifacts.get(name).map(|bytes| !bytes.is_empty())
                }
                Check::KitJudgment(name) => evidence
                    .judgments
                    .get(name)
                    .map(|&result| result == Judgment::Passed),
            };
            match passed {
                None => blockers.push(Blocker::Missing(check)),
                Some(false) => blockers.push(Blocker::Failed(check)),
                Some(true) => {}
            }
        }
        blockers
    }
}

/// A run with its evidence, named after the card it was for.
impl crate::design_map::Finished for (&Assembly<'_>, &Evidence<'_>) {
    fn card(&self) -> &str {
        self.0.kit.id
    }

    fn passed(&self, line: &str) -> bool {
        self.0.kit.required.contains(&Check::KitJudgment(line))
            && self.0.blockers(self.1).is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Blocker::{Failed, Missing};
    use Check::{KitJudgment, NonEmptyArtifact};

    const REPORT: Scenario<'_> = Scenario {
        domain: "desk",
        kind: "research",
    };
    const TRANSCRIPT: Scenario<'_> = Scenario {
        domain: "desk",
        kind: "transcribe",
    };
    const OUTPUT: Check<'_> = NonEmptyArtifact("result.txt");
    const SOURCES: Check<'_> = KitJudgment("sources support claims");

    fn report() -> Assembly<'static> {
        Assembly::new(
            REPORT,
            Playbook {
                advice: &["outline first"],
            },
            Kit {
                id: "sources",
                tools: &["search", "read"],
                required: &[OUTPUT, SOURCES],
            },
            crate::Library::default().select("desk", "aim").unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn ignoring_advice_does_not_block_but_a_failed_kit_judgment_does() {
        let run = report();
        let mut evidence = Evidence {
            scenario: REPORT,
            kit_id: "sources",
            artifacts: [("result.txt", b"findings".as_slice())].into(),
            judgments: [
                ("outline first", Judgment::Failed),
                ("sources support claims", Judgment::Passed),
            ]
            .into(),
        };
        assert!(run.blockers(&evidence).is_empty());

        evidence
            .judgments
            .insert("sources support claims", Judgment::Failed);
        assert_eq!(run.blockers(&evidence), [Failed(SOURCES)]);
    }

    #[test]
    fn shared_artifact_check_leaves_source_review_with_research() {
        let transcript = Assembly::new(
            TRANSCRIPT,
            Playbook { advice: &[] },
            Kit {
                id: "words",
                tools: &["listen"],
                required: &[OUTPUT],
            },
            crate::Library::default().select("desk", "aim").unwrap(),
        )
        .unwrap();
        let mut evidence = Evidence {
            scenario: TRANSCRIPT,
            kit_id: "words",
            artifacts: [("result.txt", b"".as_slice())].into(),
            judgments: Default::default(),
        };
        assert_eq!(transcript.blockers(&evidence), [Failed(OUTPUT)]);
        evidence.artifacts.insert("result.txt", b"spoken words");
        assert!(transcript.blockers(&evidence).is_empty());

        let research = Evidence {
            scenario: REPORT,
            kit_id: "sources",
            artifacts: [("result.txt", b"".as_slice())].into(),
            judgments: Default::default(),
        };
        assert_eq!(
            report().blockers(&research),
            [Failed(OUTPUT), Missing(SOURCES)]
        );
    }

    #[test]
    fn a_judgment_cannot_substitute_for_a_missing_artifact() {
        let evidence = Evidence {
            scenario: REPORT,
            kit_id: "sources",
            artifacts: [("notes.txt", b"notes".as_slice())].into(),
            judgments: [
                ("result.txt", Judgment::Passed),
                ("sources support claims", Judgment::Passed),
            ]
            .into(),
        };
        assert_eq!(report().blockers(&evidence), [Missing(OUTPUT)]);
    }

    #[test]
    fn identical_names_from_another_kind_cannot_satisfy_required_checks() {
        let mut foreign = Evidence {
            scenario: TRANSCRIPT,
            kit_id: "sources",
            artifacts: [("result.txt", b"spoken words".as_slice())].into(),
            judgments: [("sources support claims", Judgment::Passed)].into(),
        };
        assert_eq!(
            report().blockers(&foreign),
            [Missing(OUTPUT), Missing(SOURCES)]
        );
        foreign.scenario = REPORT;
        foreign.kit_id = "other";
        assert_eq!(
            report().blockers(&foreign),
            [Missing(OUTPUT), Missing(SOURCES)]
        );
    }
}
