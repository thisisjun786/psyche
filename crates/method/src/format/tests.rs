use super::*;

const IMAGE: &str = include_str!("../../../packs/psys-pack-general/kits/image/manifest.yaml");
const GOODS: &str =
    include_str!("../../../packs/psys-pack-general/scenarios/compare-household-goods.yaml");
const TRAIN: &str =
    include_str!("../../../packs/psys-pack-general/scenarios/book-korail-train.yaml");
const CONTRACT: &str =
    include_str!("../../../packs/psys-pack-general/scenarios/compare-contract-revisions.yaml");

fn changed(text: &str, from: &str, to: &str) -> String {
    assert!(text.contains(from), "missing fixture fragment {from}");
    text.replacen(from, to, 1)
}

#[test]
fn manifest_requires_exact_keys_and_types() {
    for (from, to) in [
        ("kind: image", "kind: image\nextra: true"),
        ("kind: image", "kind: image\nkind: image"),
        (
            "kind: image",
            "kind: image\nunavailable: {code: hold, reason: ' '}",
        ),
        (
            "kind: image",
            "kind: image\nunavailable: {code: hold, reason: wait, extra: true}",
        ),
        ("skills:", "skills:\n  extra: []"),
        (
            "entry: [image-generate, image-rent-gpu, image-judge]",
            "entry: []",
        ),
        ("listed: []", "listed: some"),
        ("listed: []", "listed: [image-generate]"),
        ("never: []", "never: [one, one]"),
        ("on_request: []", "on_request: null"),
        ("tools: [read, write, bash]", ""),
        ("read, write", "123, write"),
        ("read, write", "true, write"),
        ("read, write", "_read, write"),
        ("read, write", "a/b, write"),
        ("machine: {}", "machine: {profile: personal}"),
        ("machine: {}", "machine: {steady: 'false'}"),
        ("machine: {}", "machine: {gpu_memory: -1}"),
        ("machine: {}", "machine: {permissions: [3]}"),
        ("RENTAL_KEY", "bad secret"),
        // What needs an approval is the core's to say, never a kit's.
        ("machine: {}", "machine: {}\nask_first: [upload]"),
        ("upload,", "delete,"),
        ("images]", "'']"),
        ("artifacts: [images]", "artifacts: [], extra: []"),
        ("sandbox: true", "sandbox: false"),
        ("approval: merge", "approval: owner"),
        (
            "approval: merge",
            "source: example, commit: example, approval: merge",
        ),
        ("approval: merge", "approval: merge, extra: true"),
    ] {
        assert!(
            Manifest::parse("image", &changed(IMAGE, from, to)).is_err(),
            "{to}"
        );
    }
    assert!(Manifest::parse("image", &IMAGE.replace("RENTAL_KEY", &"x".repeat(65))).is_err());
}

#[test]
fn destinations_are_public_hosts_only() {
    for s in [
        "",
        "localhost",
        "local",
        "box.localhost",
        "a.LOCAL",
        "a.internal",
        "home.arpa",
        "127.0.0.1",
        "x.0123",
        "x.0x7f",
        "[::1]",
        "a.b:80",
        "a.b/x",
        "a.b?x",
        "a.b#x",
        "a.b@c.d",
        "https://a.b",
        "*.a.b",
        "-a.b",
        "a-.b",
        "a..b",
        "a.b.",
        "a_b.com",
        "é.com",
        &format!("{}.example", "x".repeat(64)),
    ] {
        assert!(host(s).is_err(), "{s}");
    }
    for zone in ["local", "internal", "home.arpa", "localhost"] {
        assert!(host(&format!("example.{zone}")).is_err());
    }
    assert!(host(&vec!["x".repeat(63); 4].join(".")).is_err());
    let kit = Manifest::parse(
        "image",
        &IMAGE.replace("rental.example", "RENTAL.example, rental.example"),
    )
    .unwrap();
    assert_eq!(kit.outbound, BTreeSet::from(["rental.example".into()]));
}

#[test]
fn proof_never_accepts_a_judgment_or_command() {
    for bad in [
        "vote",
        "{judged: vote}",
        "{rerun: image-judge/x, args: []}",
        "{rerun: other/x}",
        "{rerun: image-judge}",
        "{rerun: image-judge//x}",
        "{rerun: image-judge/../x}",
        "{rerun: image-judge/x -y}",
    ] {
        let text = changed(IMAGE, "{rerun: image-judge/scripts/check.mjs}", bad);
        assert!(Manifest::parse("image", &text).is_err(), "{bad}");
    }
    let judged = changed(
        IMAGE,
        "[artifacts, {rerun: image-judge/scripts/check.mjs}]",
        "[]",
    );
    assert!(
        Manifest::parse("image", &judged)
            .unwrap()
            .checks
            .proof
            .is_empty()
    );
    assert!(Manifest::parse("image", &judged.replace("[vote]", "[]")).is_err());
}

#[test]
fn spending_and_plugin_provenance_are_consistent() {
    for (from, to) in [
        ("metered", "free"),
        ("per_call", "per_token"),
        ("10000", "-1"),
        ("10000", "1, per_gpu_minute: 2"),
        ("image.judge", "gpu.rent"),
        ("service: judges", "service: judges, extra: true"),
    ] {
        assert!(
            Manifest::parse("image", &changed(IMAGE, from, to)).is_err(),
            "{to}"
        );
    }
    let pin = "abcde12345".repeat(4);
    let plugin = changed(
        IMAGE,
        "approval: merge",
        &format!("approval: owner, source: https://kits.example/repo, commit: '{pin}'"),
    );
    assert!(matches!(
        Manifest::parse("image", &plugin).unwrap().origin,
        Origin::Plugin { .. }
    ));
    for (from, to) in [
        ("https:", "http:"),
        ("owner", "merge"),
        (&pin, "abc"),
        ("kits.example", "user@kits.example"),
    ] {
        assert!(Manifest::parse("image", &changed(&plugin, from, to)).is_err());
    }
}

#[test]
fn a_kit_need_not_state_a_spend_limit_or_a_price() {
    let read = |text: &str| Manifest::parse("image", text).unwrap();
    assert_eq!(read(IMAGE).spend_limit, Some(SpendLimit::Budget));
    let none = changed(IMAGE, "spend_limit: budget", "spend_limit: none");
    assert_eq!(read(&none).spend_limit, Some(SpendLimit::None));
    let open = changed(IMAGE, "spend_limit: budget\n", "");
    assert_eq!(read(&open).spend_limit, None);
    let free = read(&changed(&open, "per_call: 10000", "per_call: 0"));
    assert!(matches!(free.paid_tools[1].price, Some(Price::PerCall(0))));
    let unpriced = read(&changed(&open, ", price: {per_call: 10000}", ""));
    assert!(unpriced.paid_tools[1].price.is_none());
    assert!(Manifest::parse("image", &changed(IMAGE, "budget", "some")).is_err());
}

fn catalog() -> Catalog<'static> {
    Catalog {
        how: &["review", "investigate"],
        what: &["topic", "document"],
        kits: &[],
        retired: "old\n",
    }
}
fn refuses(stem: &str, text: &str, edits: &[(&str, &str)]) {
    Scenario::parse(stem, text, &catalog()).unwrap();
    for &(from, to) in edits {
        assert!(
            Scenario::parse(stem, &changed(text, from, to), &catalog()).is_err(),
            "{from} => {to}"
        );
    }
}

#[test]
fn scenario_shape_and_display_rules() {
    refuses(
        "compare-household-goods",
        GOODS,
        &[
            ("version: 2", "version: 0"),
            ("version: 2", "version: 1.5"),
            ("version: 2", "version: '2'"),
            ("version: 2", "version: 2\nscript: run"),
            ("shopping", "other"),
            ("name: {", "name: {extra: x, "),
            ("Compare household goods", ""),
            ("Compare household goods", "a\\nb"),
            ("Compare household goods", &"a".repeat(201)),
            (
                "\"shopping\", \"price comparison\"",
                "\"shopping\", \"shopping\"",
            ),
            ("how: review", "how: absent"),
            ("what: topic", "what: absent"),
            ("what: topic", "what: null"),
            ("kits: []", "kits: [unknown]"),
            ("connections: []", "connections: [slack, slack]"),
            ("connections: []", "connections: [other]"),
            ("[public_web]", "[given_documents]"),
            ("[public_web]", "[public_web, public_web]"),
            ("changes_source: false", "changes_source: true"),
            ("writes: []", "writes: [upload]"),
            ("delivers: false", "delivers: true"),
            ("charges: false", "charges: true"),
            ("[once]", "[]"),
            ("[once]", "[once, once]"),
            ("[once]", "[never]"),
            ("status: runnable", "status: example_only"),
            (
                "status: runnable",
                "status: runnable, reason: {ko: x, en: y}",
            ),
            ("by: agent", "by: host"),
            ("by: agent", "by: agent\n    command: x"),
            ("synthetic: true", "synthetic: false"),
            ("handoff:", "handoff:\n  token: value"),
        ],
    );
    for bad in ["old", "two--words", "UPPER", "bad_key", "-word", "a-"] {
        assert!(
            Scenario::parse(
                bad,
                &GOODS.replace("compare-household-goods", bad),
                &catalog()
            )
            .is_err()
        );
    }
}

#[test]
fn input_constraints_belong_to_one_type() {
    refuses(
        "compare-household-goods",
        GOODS,
        &[
            ("max_length: 200", "max_length: 0"),
            ("max_length: 200", "accepts: []"),
            ("key: budget", "key: quantity"),
            ("unit: pieces", "unit: other"),
            ("min: 1", "min: -1"),
            ("max: 1000", "max: 0"),
            ("max: 1000", "max: 100000000"),
            ("max: 1000", "max: 3.5"),
            ("required: true", "required: 'yes'"),
            ("type: number", "type: date"),
            ("type: number", "type: script"),
        ],
    );
    refuses(
        "compare-contract-revisions",
        CONTRACT,
        &[
            ("[pasted_text, text_file]", "[]"),
            ("[pasted_text, text_file]", "[url]"),
            ("[pasted_text, text_file]", "[text_file, text_file]"),
            ("differs_from: previous", "differs_from: revised"),
            ("differs_from: previous", "differs_from: scope"),
            ("differs_from: previous", "differs_from: unknown"),
            ("4,000", "5,000"),
            ("[given_documents]", "[]"),
        ],
    );
    refuses(
        "book-korail-train",
        TRAIN,
        &[
            ("type: date", "type: date\n    max_length: 1"),
            ("type: time_window", "type: time_window\n    accepts: []"),
            ("https://www.korail.com", "http://www.korail.com"),
            ("www.korail.com", "localhost"),
            ("www.korail.com", "user@booking.example"),
        ],
    );
}

#[test]
fn effects_match_the_entire_referenced_release() {
    let kits = [Manifest::parse("image", IMAGE).unwrap()];
    let catalog = Catalog {
        kits: &kits,
        ..catalog()
    };
    let text = GOODS
        .replace("kits: []", "kits: [image]")
        .replace(
            "writes: []",
            "writes: [upload, order_place, mail_send, message_send]",
        )
        .replace(
            "delivers: false, charges: false",
            "delivers: true, charges: true",
        );
    let read = |s: &str| Scenario::parse("compare-household-goods", s, &catalog);
    assert!(read(&text).unwrap().effects.charges);
    // What a kit pays for decides, and not whether it states a limit.
    let open = changed(IMAGE, "spend_limit: budget\n", "");
    let open = [Manifest::parse("image", &open).unwrap()];
    let unstated = Catalog {
        kits: &open,
        ..catalog
    };
    let scenario = Scenario::parse("compare-household-goods", &text, &unstated);
    assert!(scenario.unwrap().effects.charges);
    for (from, to) in [
        ("upload, ", ""),
        ("upload, ", "upload, upload, "),
        ("[image]", "[image, image]"),
        ("delivers: true", "delivers: false"),
        ("charges: true", "charges: false"),
    ] {
        assert!(read(&changed(&text, from, to)).is_err());
    }
}

#[test]
fn documented_sample_and_optional_machine_needs() {
    let sample = include_str!("../../KITS.md")
        .split_once("```yaml\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let kit = Manifest::parse("sample", sample).unwrap();
    assert_eq!(kit.machine.gpu_memory, Some(24000));
    assert!(matches!(kit.checks.proof[1], Proof::Rerun(_)));
    assert_eq!(kit.checks.judged, ["vote"]);
    let text = IMAGE.replace("machine: {}", "machine: {os: linux, memory: 2048, steady: true, fast_link: false, permissions: [desktop]}");
    assert!(Manifest::parse("image", &text).unwrap().machine.steady);
}

#[test]
fn a_kit_context_is_optional_and_exact() {
    const RESEARCH: &str =
        include_str!("../../../packs/psys-pack-general/kits/research/manifest.yaml");
    assert!(Manifest::parse("image", IMAGE).unwrap().context.is_none());
    let context = Manifest::parse("research", RESEARCH)
        .unwrap()
        .context
        .unwrap();
    assert_eq!(context.needs, ["read", "web_search"]);
    assert_eq!(context.tiers.background, Some(Tier::Low));
    let long = format!("about: {}", "x".repeat(81));
    for (from, to) in [
        ("about: Look", long.as_str()),
        ("run: medium", "run: strong"),
        ("tiers: {", "tiers: {extra: low, "),
        ("budget: 400", "budget: much"),
        ("include: [working.md]", "include: []"),
        ("needs: [read,", "needs: [grep,"),
        ("  run: [working.md]\n", ""),
    ] {
        let text = changed(RESEARCH, from, to);
        assert!(Manifest::parse("research", &text).is_err(), "{to}");
    }
}
