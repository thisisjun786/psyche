// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use psyche_core::assembly::assemble;
use psyche_outlets::BoxFuture;
use psyche_outlets::outlets::{
    Cx, Instructing, Opening, OpeningIn, Outlet, Plug, PlugError, Plugs, Without,
};
use psyche_types::{At, Cancel, Instructions, Note, Owner, Seen, SourceRef};

fn opening() -> (OpeningIn, Cx) {
    let input = OpeningIn {
        owner: Owner::new("desk", "reader", "scribe").unwrap(),
        session: "draft".into(),
    };
    let cx = Cx {
        utc_offset_min: None,
        now: At(1),
        deadline: At(1000),
        cancel: Cancel::default(),
    };
    (input, cx)
}

struct Policy;

impl Plug<Instructing> for Policy {
    fn name(&self) -> &str {
        "policy"
    }

    fn at<'a>(
        &'a self,
        input: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Instructions, PlugError>> {
        Box::pin(async {
            Ok(Instructions {
                fixed: input.owner.agent().into(),
                session: input.session.clone(),
            })
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn engine_precedes_caller_in_both_instruction_parts() {
    let mut engines = Plugs::default();
    engines.instructing.push(Box::new(Policy));
    let caller = Instructions {
        fixed: "Keep it short.\n".into(),
        session: "Review the outline.".into(),
    };
    let plugs = assemble(engines, caller, vec![]);
    assert!(plugs.opening.is_empty());
    assert_eq!(Instructing::WITHOUT, Without::DoNotStart);

    let (input, cx) = opening();
    let mut answers = Vec::new();
    for plug in &plugs.instructing {
        let answer = plug.at(&input, &cx).await.unwrap();
        answers.push((plug.name(), answer.fixed, answer.session));
    }
    assert_eq!(
        answers,
        [
            ("policy", "scribe".into(), "draft".into()),
            (
                "caller",
                "Keep it short.\n".into(),
                "Review the outline.".into()
            ),
        ]
    );
}

struct Recall(Note);

impl Plug<Opening> for Recall {
    fn name(&self) -> &str {
        "recall"
    }

    fn at<'a>(
        &'a self,
        _: &'a OpeningIn,
        _: &'a Cx,
    ) -> BoxFuture<'a, Result<Vec<Note>, PlugError>> {
        Box::pin(async { Ok(vec![self.0.clone()]) })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn folder_guides_stay_separate_from_private_notes_and_instructions() {
    let private = Note {
        text: "Unpublished draft".into(),
        from: vec![SourceRef {
            id: "draft".into(),
            revision: 3,
        }],
        seen: Seen::ModelOnly,
    };
    let mut engines = Plugs::default();
    engines.opening.push(Box::new(Recall(private.clone())));
    let guides = vec!["outer\r\n".into(), " inner ".into()];
    let plugs = assemble(engines, Instructions::default(), guides);
    let (input, cx) = opening();
    assert_eq!(Opening::WITHOUT, Without::GoOn);
    assert_eq!(plugs.opening.len(), 2);
    let recall = &plugs.opening[0];
    let folder = &plugs.opening[1];
    assert_eq!(recall.name(), "recall");
    assert_eq!(folder.name(), "folder");
    assert_eq!(recall.at(&input, &cx).await.unwrap(), [private]);
    let notes = folder.at(&input, &cx).await.unwrap();
    let texts: Vec<_> = notes.iter().map(|note| note.text.as_str()).collect();
    assert_eq!(texts, ["outer\r\n", " inner "]);
    for note in notes {
        assert_eq!(note.seen, Seen::Everyone);
        assert!(note.from.is_empty());
    }
    assert_eq!(plugs.instructing.len(), 1);
    assert_eq!(
        plugs.instructing[0].at(&input, &cx).await.unwrap(),
        Instructions::default()
    );
}
