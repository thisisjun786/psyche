// SPDX-License-Identifier: AGPL-3.0-only
//! A repair shop looks up its customer whenever a session opens. It needs one plug and nothing but `psyche_outlets`.
//! Run `cargo run -p psyche-outlets --example repair_shop`.
use psyche_outlets::{BoxFuture, Owner, outlets::*, plug_test};
use std::collections::BTreeMap;

struct Customers(BTreeMap<String, &'static str>);

impl Plug<Opening> for Customers {
    fn name(&self) -> &str {
        "shop.customers"
    }
    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async move {
            let person = input.owner.person();
            // A new customer is no error. The session simply opens without a note.
            Ok(self
                .0
                .get(person)
                .map(|bicycle| Note {
                    text: format!("This customer brought in {bicycle}."),
                    from: vec![SourceRef {
                        id: format!("shop:{person}"),
                        revision: 1,
                    }],
                    seen: Seen::ModelOnly,
                })
                .into_iter()
                .collect())
        })
    }
}

fn plug() -> Box<dyn Plug<Opening>> {
    Box::new(Customers(
        [("mina".into(), "a red bicycle with a loose chain")].into(),
    ))
}

fn opens_for(person: &str) -> OpeningIn {
    OpeningIn {
        owner: Owner::new("repair-shop", person, "front-desk").expect("three names"),
        session: "monday".into(),
    }
}

fn known() -> Vec<Note> {
    vec![Note {
        text: "This customer brought in a red bicycle with a loose chain.".into(),
        from: vec![SourceRef {
            id: "shop:mina".into(),
            revision: 1,
        }],
        seen: Seen::ModelOnly,
    }]
}

fn main() {
    // A host takes the plug like this. Nothing in Psyche changes for it.
    let plugs = Plugs {
        opening: vec![plug()],
        ..Plugs::default()
    };
    let broken = plug_test::broken((plug, || opens_for("mina"), known()));
    println!(
        "{} stands in {} and breaks {} rules.",
        plugs.opening[0].name(),
        Opening::NAME,
        broken.len()
    );
}

#[test]
fn the_plug_keeps_the_public_contract() {
    let none = Vec::<&str>::new();
    assert_eq!(
        plug_test::broken((plug, || opens_for("mina"), known())),
        none
    );
    assert_eq!(
        plug_test::broken((plug, || opens_for("a new customer"), vec![])),
        none
    );
}
