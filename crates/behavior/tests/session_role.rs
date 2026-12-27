use psyche_behavior::{Behavior, Context, Definition, Invalid};
use psyche_outlets::{
    At, Cancel, Json, Owner,
    model::Tool,
    outlets::{Cx, HeardIn, Instructing, Note, OpeningIn, Outlet, Plug, Seen, SourceRef},
    seat_test::block,
};

const ROLE: Definition<'static> = Definition {
    product: "Field Atlas",
    rules: "Use metric units.",
    name: "Fern",
    voice: "Address the reader as Ranger.",
    duties: "Survey trees.",
    method: "Measure the canopy before filing a report.",
    needs: &["measure"],
};

fn owner() -> Owner {
    Owner::new("atlas", "ranger", "fern").unwrap()
}

fn tool(name: &str) -> Tool {
    Tool {
        name: name.into(),
        about: format!("Host tool for {name}"),
        schema: Json(r#"{"type":"object"}"#.into()),
    }
}

fn inventory() -> Vec<Tool> {
    vec![tool("measure"), tool("publish"), tool("archive")]
}

fn clock(now: u64) -> Cx {
    Cx {
        now: At(now),
        deadline: At(now + 5_000),
        cancel: Cancel::default(),
        utc_offset_min: None,
    }
}

#[test]
fn a_role_can_only_narrow_and_sort_host_tools() {
    let mut tools = inventory();
    let role = Definition {
        product: "Museum",
        name: "Iris",
        duties: "Catalog photographs.",
        method: "Ask a delegate to publish the catalog.",
        needs: &["archive"],
        ..ROLE
    };
    let agent = Behavior::for_session(
        owner(),
        "album",
        role,
        &mut tools,
        &["publish"],
        "Use shelf A.",
    )
    .unwrap();
    assert_eq!(tools, [tool("archive"), tool("measure")]);
    let input = OpeningIn {
        owner: owner(),
        session: "album".into(),
    };
    let answer = block(agent.at(&input, &clock(0))).unwrap();
    assert_eq!(answer.fixed, role.compile(&["archive", "measure"]).unwrap());
    assert_eq!(answer.session, "Use shelf A.");
}

#[test]
fn a_denied_or_absent_requirement_blocks_creation_without_changing_the_inventory() {
    for required in ["publish", "delegate"] {
        let role = Definition {
            needs: &[required],
            ..ROLE
        };
        let mut tools = inventory();
        let result = Behavior::for_session(owner(), "plot", role, &mut tools, &["publish"], "");
        assert_eq!(result.err(), Some(Invalid::Unavailable(required.into())));
        assert_eq!(tools, inventory());
    }
}

#[test]
fn missing_identity_or_duties_never_selects_a_default_agent() {
    for (role, field) in [
        (Definition { name: "", ..ROLE }, "name"),
        (
            Definition {
                duties: " ",
                ..ROLE
            },
            "duties",
        ),
    ] {
        let mut tools = inventory();
        let result = Behavior::for_session(owner(), "plot", role, &mut tools, &["publish"], "");
        assert_eq!(result.err(), Some(Invalid::Missing(field)));
        assert_eq!(tools, inventory());
    }
}

#[test]
fn both_instruction_parts_are_frozen_for_one_owner_and_session() {
    let text = "  Survey the east plot.\n";
    let agent = Behavior::for_session(owner(), "plot", ROLE, &mut inventory(), &[], text).unwrap();
    let mut input = OpeningIn {
        owner: owner(),
        session: "plot".into(),
    };
    let first = block(agent.at(&input, &clock(0))).unwrap();
    assert_eq!(first.fixed, ROLE.compile(&["measure"]).unwrap());
    assert_eq!(first.session, text);
    let notes = Context::new(owner(), |_, cx| {
        let (text, page) = if cx.now == At(0) {
            ("Morning, quiet. Last survey found two oaks.", "east")
        } else {
            ("Evening, cheerful. Last survey found three elms.", "west")
        };
        Ok(vec![Note {
            text: text.into(),
            from: vec![SourceRef {
                id: page.into(),
                revision: 1,
            }],
            seen: Seen::ModelOnly,
        }])
    });
    let turn = HeardIn {
        owner: owner(),
        session: input.session.clone(),
        words: "Report".into(),
    };
    let before = block(notes.at(&turn, &clock(0))).unwrap();
    let after = block(notes.at(&turn, &clock(86_400_000))).unwrap();
    assert_ne!(before[0].text, after[0].text);
    assert_ne!(before[0].from, after[0].from);
    assert_eq!(block(agent.at(&input, &clock(86_400_000))).unwrap(), first);

    input.session = "another".into();
    assert!(block(agent.at(&input, &clock(0))).is_err());
    input.session = "plot".into();
    input.owner = Owner::new("atlas", "visitor", "fern").unwrap();
    assert!(block(agent.at(&input, &clock(0))).is_err());
}

#[test]
fn the_combined_character_limit_rejects_the_whole_session_before_narrowing() {
    let fixed = ROLE.compile(&["measure"]).unwrap();
    let mut text = "…".repeat(Instructing::MAX_CHARS - fixed.chars().count());
    let mut tools = inventory();
    text.push('!');
    let result = Behavior::for_session(owner(), "plot", ROLE, &mut tools, &["publish"], &text);
    assert_eq!(result.err(), Some(Invalid::Oversize));
    assert_eq!(tools, inventory());
    text.pop();
    assert!(Behavior::for_session(owner(), "plot", ROLE, &mut tools, &["publish"], &text).is_ok());
}
