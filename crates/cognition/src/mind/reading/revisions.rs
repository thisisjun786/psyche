// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use crate::mind::claim::Relation;

fn case(old: (&str, &str, &str), new: (&str, &str, &str)) -> (Material, Value) {
    let mut m = scene();
    let prior = &mut m.near[0].claim;
    prior.text = old.0.into();
    prior.about = vec![old.1.into()];
    let reading = &mut m.near[1].claim;
    reading.text = format!("Guess: {}", old.2);
    reading.about = vec![old.1.into()];
    reading.evidence.clear();
    reading.derived_from = vec![record(1)];
    m.fresh[0].claim.text = new.0.into();
    m.fresh[0].claim.about = vec![new.1.into()];
    let item = json!({"about":[new.1],"guess":new.2,"because":new.0,"sources":[3],"replaces":2});
    (m, item)
}

fn accepts(mut m: Material, item: Value) {
    let subject = item["about"][0].as_str().unwrap().to_owned();
    let old = m.near[1].claim.about[0].clone();
    assert_ne!(old, subject);
    let offer = interpret(&m, json!([item]));
    assert!(offer.left_out.is_empty(), "{:?}", offer.left_out);
    let [c]: [Claim; 1] = offer.claims.try_into().unwrap();
    assert_eq!(
        c.replaces,
        Some(Replaces {
            claim: record(2),
            why: Why::Reread
        })
    );
    assert!(c.derived_from.contains(&record(3)) && c.derived_from.contains(&record(2)));
    let mut next = row(4, Kind::Reading, "");
    next.claim = c;
    m.near.push(next);
    for topic in [old, subject] {
        let h = history(&m.near, "A", &topic);
        assert_eq!(h.present, [&m.near[2]]);
        assert_eq!(h.earlier, [&m.near[1]]);
        assert_eq!(h.changes.len(), 1);
    }
}

fn rejects(m: Material, item: Value) {
    let offer = interpret(&m, json!([item]));
    assert!(offer.claims.is_empty(), "{:?}", offer.claims);
    assert_eq!(offer.left_out.len(), 1);
}

#[test]
fn recited_observation_also_names_the_new_subject() {
    let (mut m, mut item) = case(
        ("The apiary lost its queen.", "queen", "The colony may fail"),
        (
            "The apiary installed a successor.",
            "apiary",
            "The colony may recover",
        ),
    );
    m.near[0].claim.about.push("apiary".into());
    item["sources"] = json!([1, 3]);
    accepts(m, item);
}

#[test]
fn fresh_evidence_names_the_earlier_topic() {
    let (mut m, item) = case(
        ("The kiln went dark.", "kiln", "The kiln may be broken"),
        (
            "A timed relay shut the kiln off.",
            "relay",
            "A safety feature likely worked",
        ),
    );
    m.fresh[0].claim.about.push("kiln".into());
    accepts(m, item);
}

#[test]
fn both_observations_have_the_same_relation_subject() {
    let (mut m, item) = case(
        ("Rig-74 lost pressure.", "pressure", "A seal may be leaking"),
        (
            "Rig-74 is under calibration.",
            "calibration",
            "The drop may be intentional",
        ),
    );
    for c in [&mut m.near[0].claim, &mut m.fresh[0].claim] {
        c.relation = Some(Relation {
            subject: "Rig-74".into(),
            predicate: "status".into(),
            object: c.about[0].clone(),
        });
    }
    accepts(m, item);
}

#[test]
fn repeated_postponement_needs_evidence_of_the_same_recital() {
    let (mut m, item) = case(
        (
            "Imani postponed the recital.",
            "recital",
            "Imani may be unprepared",
        ),
        (
            "Imani postponed because of a blackout.",
            "Imani",
            "Imani may still be ready",
        ),
    );
    rejects(m.clone(), item.clone());
    m.fresh[0].claim.text = "A blackout made Imani postpone the recital.".into();
    m.fresh[0].claim.about.push("recital".into());
    accepts(m, item);
}

#[test]
fn repeated_closure_needs_evidence_of_the_same_workshop() {
    let (mut m, item) = case(
        ("Лев закрыл мастерскую.", "мастерскую", "Лев сменил работу"),
        ("Лев закрыл из-за ремонта.", "Лев", "Лев скоро вернётся"),
    );
    rejects(m.clone(), item.clone());
    m.fresh[0].claim.text = "Из-за ремонта Лев закрыл мастерскую.".into();
    m.fresh[0].claim.about.push("мастерскую".into());
    accepts(m, item);
}

#[test]
fn evidence_mentions_the_same_named_object_without_repeating_the_old_tag() {
    let (mut m, item) = case(
        (
            "Drought drained Lake Eris.",
            "drought",
            "The lake may dry out",
        ),
        (
            "Snowmelt refilled Lake Eris.",
            "snowmelt",
            "The lake may be safe this year",
        ),
    );
    m.near[0].claim.about.push("Lake Eris".into());
    m.fresh[0].claim.about.push("Lake Eris".into());
    accepts(m, item);
}

#[test]
fn same_speaker_and_invented_explanation_are_not_a_link() {
    let (m, mut item) = case(
        ("I sold my violin.", "violin", "Music may be less important"),
        (
            "I leased a garage.",
            "garage",
            "The garage may be a rehearsal room",
        ),
    );
    item["because"] = json!("The violin must be in the garage");
    rejects(m, item);
}

#[test]
fn same_person_doing_something_else_is_insufficient() {
    let (m, item) = case(
        ("Zuri shelved the budget.", "budget", "Zuri may lack funds"),
        ("Zuri adopted two cats.", "Zuri", "Zuri may enjoy pets"),
    );
    rejects(m, item);
}

#[test]
fn similar_names_and_equal_actions_are_not_identity() {
    let (m, item) = case(
        ("Jo abandoned the ferry.", "ferry", "Jo may be stranded"),
        (
            "MarJo abandoned a bakery.",
            "MarJo",
            "MarJo may change careers",
        ),
    );
    rejects(m, item);
}

#[test]
fn adding_unrelated_old_source_to_citations_does_not_help() {
    let (m, mut item) = case(
        ("The orchard froze.", "orchard", "The crop may fail"),
        (
            "The shuttle broke down.",
            "shuttle",
            "Travel may be delayed",
        ),
    );
    item["sources"] = json!([1, 3]);
    rejects(m, item);
}

#[test]
fn invisible_parent_cannot_supply_a_match() {
    let (mut m, item) = case(
        ("The studio shut down.", "studio", "The staff may leave"),
        (
            "The owner reopened after repairs.",
            "owner",
            "The staff may return",
        ),
    );
    m.near[0].claim.about.push("owner".into());
    m.near[0].replaced_by = Some(9);
    rejects(m, item);
}

#[test]
fn nearby_but_unrelated_parent_does_not_count() {
    let (mut m, item) = case(
        ("The pallet was lost.", "pallet", "The order may be late"),
        ("A yacht returned.", "yacht", "The race may be over"),
    );
    let mut other = row(5, Kind::Fact, "The pallet is on a yacht.");
    other.claim.about = vec!["pallet".into(), "yacht".into()];
    m.near.push(other);
    rejects(m, item);
}

#[test]
fn concept_link_is_not_an_earlier_guess() {
    let (mut m, item) = case(
        (
            "The clarinet cracked.",
            "clarinet",
            "The instrument needs repair",
        ),
        (
            "The clarinet was sold.",
            "woodwind",
            "The owner may replace it",
        ),
    );
    m.near[1].claim.relation = Some(Relation {
        subject: "clarinet".into(),
        predicate: "kind_of".into(),
        object: "woodwind".into(),
    });
    m.near[1].claim.about.push("woodwind".into());
    rejects(m, item);
}

mod different_objects {
    use super::*;

    #[test]
    fn separate_postponements() {
        let (m, item) = case(
            (
                "Imani postponed the recital.",
                "recital",
                "Imani may be unprepared",
            ),
            (
                "Imani postponed her wedding.",
                "Imani",
                "The couple may need more time",
            ),
        );
        rejects(m, item);
    }

    #[test]
    fn separate_sales() {
        let (m, item) = case(
            ("Ari sold a boat.", "boat", "Ari may be giving up sailing"),
            (
                "Ari sold a painting.",
                "Ari",
                "Ari may have found a collector",
            ),
        );
        rejects(m, item);
    }

    #[test]
    fn separate_bookings() {
        let (m, item) = case(
            (
                "Marta booked a dentist.",
                "dentist",
                "Marta may have tooth pain",
            ),
            (
                "Marta booked a flight.",
                "Marta",
                "Marta may be travelling soon",
            ),
        );
        rejects(m, item);
    }

    #[test]
    fn separate_closures() {
        let (m, item) = case(
            ("Лев закрыл мастерскую.", "мастерскую", "Лев сменил работу"),
            ("Лев закрыл окно.", "Лев", "Лев замёрз"),
        );
        rejects(m, item);
    }

    #[test]
    fn separate_loans() {
        let (m, item) = case(
            ("光 borrowed a cello.", "cello", "光 may be taking lessons"),
            ("光 borrowed a ladder.", "光", "光 may be fixing the roof"),
        );
        rejects(m, item);
    }

    #[test]
    fn separate_repairs() {
        let (m, item) = case(
            ("Ellis fixed the brakes.", "brakes", "Ellis may drive again"),
            (
                "Ellis fixed a clock.",
                "Ellis",
                "The clock may now keep time",
            ),
        );
        rejects(m, item);
    }

    #[test]
    fn two_word_name_with_a_short_tag() {
        let (m, item) = case(
            (
                "Nora Lee cancelled a class.",
                "class",
                "Nora Lee may lack students",
            ),
            (
                "Nora Lee cancelled a subscription.",
                "Nora",
                "Nora Lee may be saving money",
            ),
        );
        rejects(m, item);
    }

    #[test]
    fn two_word_name_with_a_full_tag() {
        let (m, item) = case(
            (
                "Yun Park opened a shop.",
                "shop",
                "Yun Park may be self-employed",
            ),
            (
                "Yun Park opened a letter.",
                "Yun Park",
                "Yun Park may have news",
            ),
        );
        rejects(m, item);
    }

    #[test]
    fn definite_article_before_a_title() {
        let (m, item) = case(
            (
                "The mayor approved a park.",
                "park",
                "The mayor may favor green space",
            ),
            (
                "The mayor approved a loan.",
                "mayor",
                "The mayor may support the bank",
            ),
        );
        rejects(m, item);
    }
}
