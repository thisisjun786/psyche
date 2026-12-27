// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A trusted launcher pairs original reactions with meetings while Cradle is off.
use super::*;
use psyche_cognition::mind::engine::{kind, peer::PeerEntry};
use psyche_mock_magpie::{Magpie, Reply, Request};
use psyche_outlets::commit::{Claimed, Committed, Proposal, Step, StepKey};
use psyche_types::{At, Json};
use psyche_world::life::ledger::VERSION;

const WORDS: [&str; 5] = [
    "The roses made me smile.",
    "I felt welcome at the pond.",
    "I looked forward to the walk.",
    "I liked the story about lunch.",
    "I remember the concert.",
];

fn input(request: &Request) -> Value {
    serde_json::from_str(
        request.body["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap()
}

fn respond(request: &Request, facet: Option<&str>) -> Reply {
    let text = match request.body["text"]["format"]["name"].as_str() {
        Some("form_draw") => {
            let line = &input(request)["new"][0];
            let quote = &line["text"];
            if WORDS.iter().any(|w| quote == w) {
                json!({"claims":[{"line":line["line"],"quote":quote,"text":quote,
                     "holder":"local","kind":"fact","origin":null,"about":null,
                     "relation":null,"from":null,"through":null,"always":null}]})
            } else {
                json!({"claims":[]})
            }
        }
        Some("moirai_deduce") => json!({"observations":facet.map(|facet| json!({
            "kind":facet,"topic":"garden","text":"Enjoyed our time together."}))
            .into_iter().collect::<Vec<_>>()}),
        Some("moirai_induce") => json!({"patterns":[{"text":"Seems at ease with me in the garden.",
            "confidence":"medium"}]}),
        None => return Reply::Raw(answer()),
        Some(label) => panic!("unexpected request {label}"),
    };
    Reply::Raw(response(json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":text.to_string()}]})))
}

fn world_events() -> [Value; WORDS.len()] {
    let side = |who: &str| {
        json!({"agent":who,"manner":format!("private-{who}"),
            "heard":[],"told":[],"matters":[]})
    };
    let close = |meeting: &str, who: &str, what: &str| {
        json!({
            "kind":"close","v":VERSION,"meeting":meeting,"at":1,"until":2,"ending":"left",
            "what":what,"agreed":[],"sides":[side(who),side("reed")]
        })
    };
    [
        close("garden", "core", "They watered the roses."),
        close("pond", "core", "They fed the ducks."),
        json!({"kind":"wake","v":VERSION,"agent":"core","day":0,"at":1,"until":100,
            "tries":[{"at":3,"until":4,"place":"garden","what":"Attempted walk.","with":["reed"]}],
            "plans":[],"read":[],"comments":[],"gave_up":false}),
        close("lunch", "kite", "They shared a sandwich."),
        close("concert", "core", "They heard a violin."),
    ]
}

/// Without a facet, the person has switched feelings off.
async fn interpret(facet: Option<&'static str>) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sessions = root.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    let db = Sessions::at(&sessions);
    let owner = Owner::new("psyche", "local", "core").unwrap();
    let world = Owner::new("psyche", "local", "world").unwrap();
    let chat = Gateway::new(vec![answer(); WORDS.len()]);
    let mut journals = Vec::new();
    let open = || FileSeat::open(sessions.join("engines.json")).unwrap();
    let seat = open();
    seat.start("world").await.unwrap();
    let events = world_events();
    let mut policy = json!({"owner":["psyche","local","core"],"sessions":{},
        "answers":{},"reactions":[],"experiences":[]});
    for (i, event) in events.iter().enumerate() {
        let step = Step {
            owner: world.clone(),
            engine: "world".into(),
            key: StepKey(format!("life/{i}")),
            seen: None,
            basis: vec![],
        };
        let Claimed::Yours(lease) = seat.claim(step, At(1), 100, 3).await.unwrap() else {
            panic!("could not claim world step {i}")
        };
        let row = Proposal {
            at: At(1),
            kind: format!("life_{}", event["kind"].as_str().unwrap()),
            body: Json(event.to_string()),
            made_from: vec![],
        };
        let Committed::Written(ids) = seat.commit(lease, vec![row]).await.unwrap() else {
            panic!("could not commit world step {i}")
        };
        let key = SessionKey {
            owner: owner.clone(),
            name: format!("past{i}"),
        };
        finish(
            run(root, &chat, &key.name).args(["--engines", "none"]),
            WORDS[i],
        );
        let items = db.entries(&key).unwrap().items;
        let line = items
            .iter()
            .find(|it| matches!(&it.event, Entry::Words(w) if w.text == WORDS[i]))
            .unwrap();
        // Even a witnessed meeting needs the exact original journal revision.
        let revision = if event["meeting"] == "concert" {
            line.revision + 1
        } else {
            line.revision
        };
        policy["sessions"][&key.name] = json!(true);
        policy["experiences"].as_array_mut().unwrap().push(json!({
            "session":key.name,"seq":line.seq,"revision":revision,"id":i,
            "start":0,"end":WORDS[i].len(),"target":"person","world_record":ids[0]
        }));
        journals.push((key, items));
    }
    let originals = seat.read("world", &world, 0, usize::MAX).await.unwrap();
    let gateway = Magpie::answering(move |request| respond(request, facet));
    finish(
        run(root, &chat, "return")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("PSYCHE_MIND", "on")
            .env("PSYCHE_PEER_FEELINGS", "on")
            .env(
                "PSYCHE_FEELINGS",
                if facet.is_some() { "on" } else { "off" },
            )
            .env("PSYCHE_PEER_POLICY", policy.to_string())
            .env("PSYCHE_WORLD", "off")
            .args(["--engines", "moirai,cradle", "--wait-engines"]),
        "Hello again.",
    );

    let hidden = [
        "private-core",
        "private-reed",
        "private-kite",
        "Attempted walk.",
        "They shared a sandwich.",
        "They heard a violin.",
    ];
    let shared = ["They watered the roses.", "They fed the ducks."];
    let mut seen = Vec::new();
    for request in gateway.requests() {
        let body = request.body.to_string();
        for secret in hidden {
            assert!(!body.contains(secret), "{secret}");
        }
        if request.body["text"]["format"]["name"] == "moirai_deduce" {
            let schema = request.body["text"]["format"].to_string();
            for kind in ["\"feeling\"", "\"relationship\""] {
                assert_eq!(schema.contains(kind), facet.is_some(), "{kind}");
            }
            let data = input(&request);
            seen.push((data["quote"].clone(), data["witnessed_event"].clone()));
        } else {
            for fact in shared {
                assert!(
                    !body.contains(fact),
                    "meeting outside private interpretation"
                );
            }
        }
    }
    assert_eq!(seen.len(), 2, "{seen:?}");
    for i in 0..2 {
        assert!(seen.contains(&(json!(WORDS[i]), json!(shared[i]))));
    }
    let seat = open();
    let memory = seat.read("moirai", &owner, 0, usize::MAX).await.unwrap();
    for record in &memory {
        for fact in hidden.into_iter().chain(shared) {
            assert!(!record.proposal.body.0.contains(fact), "{fact}");
        }
    }
    // All reactions became direct claims, including the three negative controls.
    let claims: Vec<Value> = memory
        .iter()
        .filter(|r| r.proposal.kind == kind::CLAIM)
        .map(|r| serde_json::from_str(&r.proposal.body.0).unwrap())
        .collect();
    for words in WORDS {
        assert!(claims.iter().any(|c| c["text"] == words));
    }
    let peers: Vec<PeerEntry> = memory
        .iter()
        .filter(|r| r.proposal.kind == kind::PEER)
        .map(|r| serde_json::from_str(&r.proposal.body.0).unwrap())
        .collect();
    assert_eq!(peers.len(), usize::from(facet.is_some()));
    for peer in &peers {
        assert_eq!(json!(peer.kind), json!(facet));
        assert!(peer.valid_for(&owner));
        assert_eq!(peer.target, owner.person());
        assert_eq!(peer.evidence.len(), 2);
        for i in 0..2 {
            assert!(
                peer.evidence
                    .iter()
                    .any(|e| e.world_record == Some(originals[i].seq) && e.reason == WORDS[i])
            );
        }
    }
    assert_eq!(
        seat.read("world", &world, 0, usize::MAX).await.unwrap(),
        originals
    );
    for (key, items) in journals {
        assert_eq!(db.entries(&key).unwrap().items, items);
    }
}

#[tokio::test]
async fn only_witnessed_meetings_inform_feelings_and_relationships_with_world_off() {
    interpret(Some("feeling")).await;
    interpret(Some("relationship")).await;
}

#[tokio::test]
async fn switching_feelings_off_overrides_the_launcher() {
    interpret(None).await;
}
