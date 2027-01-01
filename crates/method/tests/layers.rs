use std::collections::BTreeMap;
use std::io::{self, Cursor, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use psys_method::{
    Asset, Change, Draft, Error, Layer, Library, Package, Publisher, Summary, Trial,
};
use psys_types::Door;
use sha2::{Digest, Sha256};

fn page(name: &str, description: &str, body: &str) -> String {
    format!("---\nname: '{name}'\ndescription: '{description}'\n---\n{body}")
}

fn package(name: &str, body: &str) -> Package {
    Package::index(
        name,
        BTreeMap::from([(
            "SKILL.md".into(),
            Asset::from(page(name, "when needed", body).into_bytes()),
        )]),
    )
    .unwrap()
}

fn pass(library: &mut Library, domain: &str, draft: &Draft) {
    library
        .review(
            draft,
            Trial {
                domain,
                hash: draft.hash(),
                cases: &[("sample", true)],
            },
        )
        .unwrap();
}

#[test]
fn index_stops_at_end_of_header_and_only_the_selected_pin_opens_its_resources() {
    let header = page("invoice", "check a bill", "");
    let body = "Read the total";
    let opens = Arc::new(AtomicUsize::new(0));
    let count = opens.clone();
    let document = Asset::deferred(
        Sha256::digest(format!("{header}{body}")).into(),
        move || -> io::Result<Box<dyn Read>> {
            let first = count.fetch_add(1, Ordering::Relaxed) == 0;
            // The catalog reader cannot read even one byte beyond front matter.
            struct BeyondHeader;
            impl Read for BeyondHeader {
                fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                    panic!("read the body during discovery")
                }
            }
            if first {
                Ok(Box::new(
                    Cursor::new(header.clone().into_bytes()).chain(BeyondHeader),
                ))
            } else {
                Ok(Box::new(Cursor::new(
                    format!("{header}{body}").into_bytes(),
                )))
            }
        },
    );
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let script = Asset::deferred(Sha256::digest(b"script").into(), move || {
        count.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(Cursor::new(b"script")))
    });
    let files = BTreeMap::from([
        ("SKILL.md".into(), document),
        ("scripts/check".into(), script),
    ]);
    let mut library = Library::default();
    library
        .install(Publisher::Team, Package::index("invoice", files).unwrap())
        .unwrap();
    let index = library.catalog("billing");
    let Summary { name, description } = index.iter().find(|s| s.name == "invoice").unwrap();
    assert_eq!(
        (name.as_str(), description.as_str()),
        ("invoice", "check a bill")
    );
    let location = library.locate("billing", "invoice").unwrap();
    assert_eq!(
        (location.layer, location.folder, location.document),
        (Layer::Team, "invoice", "SKILL.md")
    );
    library.select("billing", "tdd").unwrap();
    assert_eq!(opens.load(Ordering::Relaxed), 1);
    let pin = library.select("billing", "invoice").unwrap();
    assert_eq!(pin.body(), body);
    assert_eq!(opens.load(Ordering::Relaxed), 2);
    assert_eq!(reads.load(Ordering::Relaxed), 0);
    assert_eq!(pin.resource("scripts/check").unwrap(), b"script");
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert!(pin.resource("../SKILL.md").is_err());
}

#[test]
fn portable_release_is_stable_under_learning_and_user_beats_team_beats_official_beats_agent() {
    let mut library = Library::default();
    let original = library.select("code", "tdd").unwrap();
    assert_eq!(original.layer(), Layer::Official);
    assert!(original.body().contains("## Workflow"));
    assert_eq!(
        original.hash(),
        Library::default().select("code", "tdd").unwrap().hash()
    );
    let learned = package("tdd", "agent").draft().unwrap();
    pass(&mut library, "code", &learned);
    let unchanged = library.select("code", "tdd").unwrap();
    assert_eq!(
        (unchanged.hash(), unchanged.body()),
        (original.hash(), original.body())
    );
    library
        .install(Publisher::Team, package("tdd", "team"))
        .unwrap();
    assert_eq!(library.select("code", "tdd").unwrap().body(), "team");
    let user = Package::index(
        "ｔdd",
        BTreeMap::from([
            ("skill.md".into(), Asset::from(b"ignored".to_vec())),
            (
                "SKILL.md".into(),
                Asset::from(page(" tdd ", "preferred", "user").into_bytes()),
            ),
        ]),
    )
    .unwrap();
    library.install(Publisher::User, user).unwrap();
    let pin = library.select("code", " ｔdd ").unwrap();
    assert_eq!(pin.layer(), Layer::User);
    assert_eq!(pin.body(), "user");
    assert!(pin.preferred_uppercase());
    assert_eq!(
        pin.shadowed(),
        &[Layer::Team, Layer::Official, Layer::Agent]
    );
    assert_eq!(
        library
            .catalog("code")
            .iter()
            .filter(|s| s.name == "tdd")
            .count(),
        1
    );
    assert!(matches!(
        library.install(Publisher::User, package("tdd", "duplicate")),
        Err(Error::Duplicate)
    ));
}

#[test]
fn lowercase_fallback_unicode_limits_and_typed_fields_are_uniform() {
    let index = |folder: &str, name: &str, desc: &str, compat: &str| {
        let page = format!(
            "---\r\nname: '{name}'\r\ndescription: '{desc}'\r\ncompatibility: {compat}\r\n---\r\nsteps"
        );
        Package::index(
            folder,
            BTreeMap::from([("skill.md".into(), Asset::from(page.into_bytes()))]),
        )
    };
    let name = "가".repeat(64);
    let package = index(&name, &name, &"일".repeat(1024), &"이".repeat(500)).unwrap();
    let mut library = Library::default();
    library.install(Publisher::Team, package).unwrap();
    assert_eq!(library.select("work", &name).unwrap().body(), "steps");
    for invalid in [
        index("x", "y", "purpose", "os"),
        index("x", "x", "", "os"),
        index("x", "x", "desc", "123"),
        index("x", "x", "desc", "[os]"),
        index("x", "x", "desc", &"a".repeat(501)),
        index("x", "x", &"d".repeat(1025), "os"),
        index(&"a".repeat(65), &"a".repeat(65), "desc", "os"),
        index("a--b", "a--b", "desc", "os"),
    ] {
        assert!(invalid.is_err());
    }
}

#[test]
fn broken_structure_empty_procedure_and_unchecked_or_failed_drafts_cannot_be_selected() {
    let mut library = Library::default();
    for bytes in [
        "no header",
        "---\nname: bill\ndescription: [invalid]\n---\nsteps",
        "---\nname: bill\ndescription: text",
    ] {
        assert!(
            Package::index(
                "bill",
                BTreeMap::from([("SKILL.md".into(), Asset::from(bytes.as_bytes().to_vec()))])
            )
            .is_err()
        );
    }
    assert!(package("bill", "  ").draft().is_err());
    let draft = package("bill", "find totals").draft().unwrap();
    assert!(library.select("tax", "bill").is_err());
    for cases in [&[][..], &[("invoice", false)], &[("receipt", true)]] {
        assert!(
            library
                .review(
                    &draft,
                    Trial {
                        domain: "tax",
                        hash: draft.hash(),
                        cases
                    }
                )
                .is_err()
        );
        assert!(!library.catalog("tax").iter().any(|s| s.name == "bill"));
    }
    let replacement = package("bill", "include refunds").draft().unwrap();
    let cases = &[("invoice", true), ("receipt", true)];
    assert!(
        library
            .review(
                &replacement,
                Trial {
                    domain: "tax",
                    hash: draft.hash(),
                    cases
                }
            )
            .is_err()
    );
    library
        .review(
            &replacement,
            Trial {
                domain: "tax",
                hash: replacement.hash(),
                cases,
            },
        )
        .unwrap();
    assert_eq!(
        library.select("tax", "bill").unwrap().body(),
        "include refunds"
    );
}

#[test]
fn real_cases_are_domain_local_and_rollback_preserves_running_pins() {
    let mut library = Library::default();
    let first = package("detect", "first").draft().unwrap();
    pass(&mut library, "billing", &first);
    assert!(library.select("medical", "detect").is_err());
    pass(&mut library, "medical", &first);
    let next = package("detect", "second").draft().unwrap();
    pass(&mut library, "medical", &next);
    let running = library.select("medical", "detect").unwrap();
    assert_eq!(running.hash(), next.hash());
    assert_ne!(running.hash(), first.hash());
    assert!(
        library
            .withdraw("medical", "detect", [0; 32], "unknown revision")
            .is_err()
    );
    library
        .withdraw("medical", "detect", running.hash(), "false alarm")
        .unwrap();
    assert_eq!(running.body(), "second");
    assert_eq!(library.select("medical", "detect").unwrap().body(), "first");
    assert!(
        library
            .review(
                &next,
                Trial {
                    domain: "medical",
                    hash: next.hash(),
                    cases: &[("sample", true)]
                }
            )
            .is_err()
    );
    library
        .withdraw("medical", "detect", first.hash(), "another")
        .unwrap();
    assert!(library.select("medical", "detect").is_err());
    assert_eq!(
        library.select("billing", "detect").unwrap().hash(),
        first.hash()
    );
}

#[test]
fn only_reassignment_copies_the_named_skills_and_edits_require_fresh_validation() {
    let mut owner = Library::default();
    for name in ["billing", "other"] {
        pass(
            &mut owner,
            "desk",
            &package(name, "original").draft().unwrap(),
        );
    }
    assert!(
        owner
            .handoff("desk", Change::Temporary, &["billing"])
            .unwrap()
            .is_empty()
    );
    let mut copies = owner
        .handoff("desk", Change::Reassigned, &["billing"])
        .unwrap();
    assert_eq!(copies.len(), 1);
    let mut files = copies.remove("billing").unwrap();
    assert_eq!(
        files["SKILL.md"],
        page("billing", "when needed", "original").as_bytes()
    );
    files.insert(
        "SKILL.md".into(),
        page("billing", "new", "edited").into_bytes(),
    );
    let edited = Package::index(
        "billing",
        files
            .into_iter()
            .map(|(path, bytes)| (path, Asset::from(bytes)))
            .collect(),
    )
    .unwrap()
    .draft()
    .unwrap();
    let mut recipient = Library::default();
    assert!(recipient.select("desk", "billing").is_err());
    pass(&mut recipient, "desk", &edited);
    assert_eq!(
        recipient.select("desk", "billing").unwrap().body(),
        "edited"
    );
    assert_eq!(owner.select("desk", "billing").unwrap().body(), "original");
    assert!(recipient.select("desk", "other").is_err());
}

#[test]
fn changed_references_fail_closed_and_changing_only_a_script_changes_the_tested_revision() {
    let draft = |script: &[u8]| {
        Package::index(
            "scan",
            BTreeMap::from([
                (
                    "SKILL.md".into(),
                    Asset::from(page("scan", "when needed", "scan files").into_bytes()),
                ),
                ("scripts/check".into(), Asset::from(script.to_vec())),
            ]),
        )
        .unwrap()
        .draft()
        .unwrap()
    };
    assert_ne!(draft(b"a").hash(), draft(b"b").hash());
    let mut library = Library::default();
    let reference = Asset::deferred(Sha256::digest(b"approved").into(), || {
        Ok(Box::new(Cursor::new(b"edited")))
    });
    let files = BTreeMap::from([
        (
            "SKILL.md".into(),
            Asset::from(page("scan", "when needed", "scan files").into_bytes()),
        ),
        ("references/form".into(), reference),
    ]);
    library
        .install(Publisher::User, Package::index("scan", files).unwrap())
        .unwrap();
    assert!(matches!(
        library
            .select("work", "scan")
            .unwrap()
            .resource("references/form"),
        Err(Error::Changed)
    ));
}

#[test]
fn invalid_manifest_and_schema_cannot_enter_any_layer() {
    for extra in [
        "metadata: [one]",
        "metadata: {version: 1}",
        "license: false",
        "allowed-tools: {shell: true}",
        "disable-model-invocation: true",
        "compatibility: '   '",
        "name: duplicate",
    ] {
        let page = format!("---\nname: scan\ndescription: review\n{extra}\n---\nprocedure");
        let files = [("SKILL.md".into(), Asset::from(page.into_bytes()))].into();
        assert!(Package::index("scan", files).is_err(), "{extra}");
    }
    for path in [
        "../out",
        "/absolute",
        "dir/../../other",
        "scripts\\run",
        "C:drive",
        "dir//file",
        "dir/./file",
    ] {
        let files = [
            (
                "SKILL.md".into(),
                Asset::from(page("scan", "review", "procedure").into_bytes()),
            ),
            (path.into(), Asset::from(Vec::new())),
        ]
        .into();
        assert!(Package::index("scan", files).is_err(), "{path}");
    }
}

#[test]
fn an_agent_revision_freezes_the_reviewed_script_and_bad_retests_cannot_resurface() {
    let mut library = Library::default();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let script = Asset::deferred(Sha256::digest(b"tested").into(), move || {
        if count.fetch_add(1, Ordering::Relaxed) == 0 {
            Ok(Box::new(Cursor::new(b"tested")))
        } else {
            Err(io::Error::other("original removed"))
        }
    });
    let package_files = [
        (
            "SKILL.md".into(),
            Asset::from(page("scan", "review", "use check").into_bytes()),
        ),
        ("scripts/check".into(), script),
    ]
    .into();
    let first = Package::index("scan", package_files)
        .unwrap()
        .draft()
        .unwrap();
    assert_eq!(first.resource("scripts/check").unwrap(), b"tested");
    pass(&mut library, "desk", &first);
    let pin = library.select("desk", "scan").unwrap();
    assert_eq!(pin.layer(), Layer::Agent);
    assert_eq!(pin.hash(), first.hash());
    let second = package("scan", "next").draft().unwrap();
    pass(&mut library, "desk", &second);
    assert!(
        library
            .review(
                &first,
                Trial {
                    domain: "desk",
                    hash: first.hash(),
                    cases: &[("sample", false)]
                }
            )
            .is_err()
    );
    library
        .withdraw("desk", "scan", second.hash(), "alert")
        .unwrap();
    assert!(library.select("desk", "scan").is_err());
    assert_eq!(pin.resource("scripts/check").unwrap(), b"tested");
    assert_eq!(calls.load(Ordering::Relaxed), 1);
}

#[test]
fn late_reports_remove_only_the_bad_fallback_in_the_reported_domain() {
    let mut library = Library::default();
    let old = package("scan", "old").draft().unwrap();
    let new = package("scan", "new").draft().unwrap();
    pass(&mut library, "one", &old);
    pass(&mut library, "two", &old);
    pass(&mut library, "one", &new);
    library
        .withdraw("one", "scan", old.hash(), "late report")
        .unwrap();
    assert_eq!(library.select("one", "scan").unwrap().hash(), new.hash());
    library
        .withdraw("one", "scan", new.hash(), "another report")
        .unwrap();
    assert!(library.select("one", "scan").is_err());
    assert_eq!(library.select("two", "scan").unwrap().hash(), old.hash());
}

#[test]
fn assembly_rejects_a_method_pinned_for_another_domain() {
    use psys_method::kit::{Assembly, Kit, Playbook, Scenario};
    let mut library = Library::default();
    let draft = package("scan", "check tax").draft().unwrap();
    pass(&mut library, "tax", &draft);
    let pin = library.select("tax", "scan").unwrap();
    let medical = Scenario {
        domain: "medical",
        kind: "research",
    };
    let kit = Kit {
        id: "health",
        tools: &[],
        required: &[],
    };
    assert!(Assembly::new(medical, Playbook { advice: &[] }, kit, pin).is_err());
}

#[test]
fn all_reports_from_in_flight_runs_become_required_regressions_after_withdrawal() {
    let mut library = Library::default();
    let old = package("scan", "old").draft().unwrap();
    pass(&mut library, "desk", &old);
    for case in ["missed table", "missed appendix", "missed table"] {
        library.withdraw("desk", "scan", old.hash(), case).unwrap();
    }
    let new = package("scan", "include both").draft().unwrap();
    let cases = [
        ("sample", true),
        ("missed table", true),
        ("missed appendix", true),
    ];
    let trial = |count| Trial {
        domain: "desk",
        hash: new.hash(),
        cases: &cases[..count],
    };
    assert!(matches!(
        library.review(&new, trial(2)),
        Err(Error::Unverified)
    ));
    assert!(library.select("desk", "scan").is_err());
    library.review(&new, trial(3)).unwrap();
    assert_eq!(library.select("desk", "scan").unwrap().hash(), new.hash());
}

#[test]
fn coding_requires_both_a_declaration_and_real_tools() {
    use psys_method::start::{Procedure, Registration};
    let tools = ["read".to_owned(), "edit".into(), "shell".into()];
    let capabilities = ["coding".to_owned()];
    for declared in [false, true] {
        for wired in [false, true] {
            for procedure in [
                Procedure::Goal("work-on", "code"),
                Procedure::Worker("code"),
                Procedure::Conversation("work-on", "code"),
            ] {
                let registration = Registration {
                    procedure,
                    capability: "coding",
                    tools: &tools,
                    instructions: "",
                };
                let selected = registration
                    .pin(
                        if declared { &capabilities } else { &[] },
                        if wired {
                            &["read", "shell", "edit"]
                        } else {
                            &["read"]
                        },
                    )
                    .unwrap();
                assert_eq!(selected.is_some(), declared && wired);
                if let Some(body) = selected {
                    assert!(
                        (8..=20).contains(&body.lines().count()),
                        "{}",
                        body.lines().count()
                    );
                    assert!(
                        (200..=450).contains(&(body.len() / 4)),
                        "{}",
                        body.len() / 4
                    );
                }
            }
        }
    }
}

#[test]
fn an_unknown_procedure_is_named() {
    use psys_method::start::{Procedure, Registration};
    let tools = ["read".to_owned()];
    let check = |procedure, instructions| {
        Registration {
            procedure,
            capability: "writing",
            tools: &tools,
            instructions,
        }
        .check()
        .map_err(|error| error.to_string())
    };
    for (procedure, text) in [
        (
            Procedure::Goal("wrok-on", "code"),
            "unknown workflow method \"wrok-on\"",
        ),
        (
            Procedure::Conversation("review", "poem"),
            "unknown workflow target \"poem\"",
        ),
        (
            Procedure::Worker("reserch"),
            "unknown worker kind without instructions \"reserch\"",
        ),
    ] {
        assert_eq!(check(procedure, ""), Err(text.into()));
    }
    // A kit of the product's own, and one whose tools are missing here.
    assert_eq!(check(Procedure::Worker("proofreader"), "Check it."), Ok(()));
    assert_eq!(check(Procedure::Goal("review", "draft"), ""), Ok(()));
}

#[test]
fn only_a_human_request_opens_a_restricted_playbook() {
    let library = Library::default();
    for name in ["arena", "swarm", "interrogate"] {
        assert!(library.select("code", name).is_err());
        assert!(library.catalog("code").iter().all(|s| s.name != name));
        let pin = library.on_request("code", name).unwrap();
        assert_eq!(pin.summary().name, name);
        assert!(pin.body().contains("## "));
        assert_eq!(pin.layer(), Layer::Official);
    }
    assert!(library.on_request("code", "which-skill").is_err());
}

#[test]
fn portable_workflows_do_not_prescribe_unavailable_host_commands() {
    use psys_method::start::{Procedure, Registration};
    for how in ["verify", "write"] {
        let body = Registration {
            procedure: Procedure::Conversation(how, "topic"),
            capability: "support",
            tools: &["read".into()],
            instructions: "",
        }
        .pin(&["support".into()], &["read"])
        .unwrap()
        .unwrap();
        assert!(body.contains("# Target: topic"));
        for unavailable in [
            "`bash`",
            "`search`",
            "`web_search`",
            "`open`",
            "`goal_open`",
        ] {
            assert!(!body.contains(unavailable));
        }
    }
}

#[test]
fn the_harness_comes_with_the_release_and_only_a_person_opens_it() {
    let library = Library::default();
    let offered: Vec<_> = library
        .offered("conversation")
        .iter()
        .map(|pin| pin.summary().name.clone())
        .collect();
    let harness = [
        "backprop",
        "blast-radius",
        "clean-v0",
        "cook",
        "debloat",
        "demock",
        "devkit",
        "evalcheck",
        "interrogate",
        "readback",
        "redteam",
        "teach",
        "trim",
        "verdict",
        "why",
    ];
    for name in Door::ALL.map(Door::name).into_iter().chain(harness) {
        assert!(offered.iter().any(|n| n == name), "{name}");
        assert!(library.select("conversation", name).is_err(), "{name}");
        let pin = library.on_request("conversation", name).unwrap();
        assert_eq!(pin.layer(), Layer::Official);
        let same = Library::default().on_request("conversation", name).unwrap();
        assert_eq!(pin.hash(), same.hash());
    }
    assert!(library.on_request(" ", "dw").is_err());
    let catalog: Vec<_> = library.catalog("conversation");
    assert_eq!(
        catalog.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["aim", "tdd"]
    );
}

#[test]
fn every_playbook_the_index_names_opens_on_request() {
    let devkit = Library::default().on_request("code", "devkit").unwrap();
    let rows = devkit.body().lines().filter_map(|line| {
        let mut cells = line.strip_prefix("| ")?.split(" | ");
        cells.nth(1)?.strip_prefix('`')?.strip_suffix('`')
    });
    let names: Vec<_> = rows.collect();
    assert_eq!(names.len(), 19);
    for name in names {
        let text = devkit.resource(&format!("playbooks/{name}.md")).unwrap();
        assert!(text.starts_with(b"### "), "{name}");
    }
    assert!(devkit.resource("playbooks/none.md").is_err());
}

#[test]
fn a_layer_above_the_release_replaces_a_requested_skill_and_one_below_does_not() {
    use Layer::{Official, Team, User};
    let mut library = Library::default();
    library
        .install(Publisher::Team, package("dg", "team"))
        .unwrap();
    let pin = library.on_request("desk", "dg").unwrap();
    assert_eq!((pin.layer(), pin.body()), (Team, "team"));
    assert_eq!(pin.shadowed(), &[Official]);
    library
        .install(Publisher::User, package("dg", "user"))
        .unwrap();
    let pin = library.on_request("desk", "dg").unwrap();
    assert_eq!((pin.layer(), pin.body()), (User, "user"));
    assert_eq!(pin.shadowed(), &[Team, Official]);
}

#[test]
fn a_door_opens_by_both_names_whichever_one_a_replacement_carries() {
    use Layer::{Official, Team, User};
    let mut library = Library::default();
    for door in Door::ALL {
        let open = |name| library.on_request("desk", name).unwrap();
        let (now, old) = (open(door.name()), open(door.old_name()));
        assert_eq!(now.summary().name, door.name());
        assert_eq!((now.hash(), old.layer()), (old.hash(), Official));
    }
    let mut add = |publisher, name, text| {
        library.install(publisher, package(name, text)).unwrap();
        let open = |name| {
            let pin = library.on_request("desk", name).unwrap();
            (pin.layer(), pin.body().to_owned())
        };
        assert_eq!(open("dg"), open("fg"));
        let offered = library.offered("desk");
        let names = offered.iter().map(|pin| pin.summary().name.as_str());
        assert_eq!(names.filter(|n| ["dg", "fg"].contains(n)).count(), 1);
        open("dg")
    };
    assert_eq!(add(Publisher::Team, "fg", "old"), (Team, "old".into()));
    assert_eq!(add(Publisher::Team, "dg", "new"), (Team, "new".into()));
    // The layer decides before the name does.
    assert_eq!(add(Publisher::User, "fg", "mine"), (User, "mine".into()));
}
