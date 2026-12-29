// SPDX-License-Identifier: AGPL-3.0-only
use psyche_contract::compatibility::{Assignment, Phase, Refusal, Tested, Versions};
use semver::Version;

fn build(patch: u64) -> Versions {
    Versions {
        app: Version::new(1, 0, 0),
        core: Version::new(1, 4, patch),
        helper: Version::new(1, 1, patch),
    }
}

fn trial(failure: Option<Phase>) -> Result<Tested, Refusal> {
    Tested::rehearse(
        build(1),
        build(2),
        &["a", "b", "c"],
        |phase, versions, jobs| {
            let mut results: Vec<_> = jobs.iter().map(|key| (key.to_string(), "done")).collect();
            assert_eq!(
                versions,
                &build(match phase {
                    Phase::Baseline | Phase::Rollback => 1,
                    _ => 2,
                })
            );
            if failure == Some(phase) {
                match phase {
                    Phase::Candidate => results[0].1 = "different",
                    Phase::Resume => results.push(results[0].clone()),
                    Phase::Rollback => return None,
                    _ => results.clear(),
                }
            }
            Some(results)
        },
    )
}

#[test]
fn every_failed_rehearsal_blocks_the_replacement() {
    for phase in [
        Phase::Baseline,
        Phase::Candidate,
        Phase::Interrupt,
        Phase::Resume,
        Phase::Rollback,
    ] {
        assert_eq!(trial(Some(phase)).unwrap_err(), Refusal::Rehearsal(phase));
    }
    assert_eq!(
        Tested::rehearse::<()>(build(1), build(2), &["a", "a", "b"], |_, _, _| panic!())
            .unwrap_err(),
        Refusal::Workload
    );
}

#[test]
fn a_reconnecting_helper_can_only_report_its_own_outstanding_work() {
    let saved = {
        let previous = Tested::rehearse(build(0), build(1), &["a", "b", "c"], |_, _, jobs| {
            Some(jobs.iter().map(|key| (key.to_string(), ())).collect())
        })
        .unwrap();
        let pending = previous.assign(&build(1), "west", "job").unwrap();
        serde_norway::to_string(&pending).unwrap()
    };
    let current = trial(None).unwrap();
    let pending: Assignment = serde_norway::from_str(&saved).unwrap();
    for invalid in [
        saved.replace("west", "' '"),
        saved.replace("job: job", "job: ''"),
        saved.replace("v1:", "v2:"),
        format!("{saved}extra: value\n"),
    ] {
        assert_ne!(saved, invalid);
        assert!(
            serde_norway::from_str::<Assignment>(&invalid).is_err(),
            "{invalid}"
        );
    }
    current.assign(&build(2), "west", "next").unwrap();
    for untested in [
        build(1),
        Versions {
            app: Version::new(1, 1, 0),
            ..build(2)
        },
        Versions {
            core: build(1).core,
            ..build(2)
        },
        Versions {
            helper: build(1).helper,
            ..build(2)
        },
        Versions {
            helper: build(3).helper,
            ..build(2)
        },
    ] {
        assert_eq!(
            current.assign(&untested, "west", "next").unwrap_err(),
            Refusal::Untested
        );
    }
    assert!(pending.accepts_report(&build(1), "west", "job"));
    assert!(!pending.accepts_report(&build(1), "east", "job"));
    assert!(!pending.accepts_report(&build(1), "west", "next"));
    assert!(!pending.accepts_report(&build(2), "west", "job"));
}
