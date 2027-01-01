// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::os::unix::fs::PermissionsExt;

#[path = "tests/paired.rs"]
mod paired;

const VALUE: &str = "stencil-pass-0001";

fn read(set: &[(&str, &str)]) -> Result<Option<Pass>, String> {
    let keychain = || panic!("nobody asked for the keychain");
    read_with(set, &keychain)
}

fn read_with(
    set: &[(&str, &str)],
    keychain: &dyn Fn() -> Result<String, String>,
) -> Result<Option<Pass>, String> {
    let find = |name: &str| {
        let found = set.iter().find(|(key, _)| *key == name);
        found.map(|(_, value)| value.into())
    };
    Pass::read(find, keychain)
}

#[test]
fn a_key_comes_from_a_setting_then_the_file_then_an_allowed_keychain() {
    let home = tempfile::tempdir().unwrap();
    let at = ("HOME", home.path().to_str().unwrap());
    let key = |set: &[(&str, &str)]| {
        let pass = read_with(set, &|| Ok("from-keychain".into())).ok().unwrap();
        pass.map(|pass| pass.hidden().to_owned())
    };
    assert_eq!(key(&[at]), None);
    assert_eq!(key(&[at, (KEYCHAIN, "0")]), None);
    let allowed = (KEYCHAIN, "1");
    assert_eq!(key(&[at, allowed]).as_deref(), Some("from-keychain"));

    let file = home.path().join(FILE);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "from-file\n").unwrap();
    let mode = |mode| std::fs::set_permissions(&file, PermissionsExt::from_mode(mode)).unwrap();
    mode(0o600);
    assert_eq!(key(&[at, allowed]).as_deref(), Some("from-file"));
    let (first, second) = ((KEYS[0], "first"), (KEYS[1], "second"));
    assert_eq!(key(&[at, second]).as_deref(), Some("second"));
    assert_eq!(key(&[at, second, first]).as_deref(), Some("first"));
    assert_eq!(
        key(&[at, second, (KEYS[0], " ")]).as_deref(),
        Some("second")
    );

    mode(0o644);
    let why = read(&[at]).err().unwrap();
    assert!(
        why.contains("chmod 600") && !why.contains("from-file"),
        "{why}"
    );
}

#[test]
fn what_cannot_be_used_is_named_without_its_value() {
    let key = (KEYS[1], VALUE);
    for (bad, name) in [
        ((KEYS[0], "two words"), KEYS[0]),
        ((KEYS[0], "RIYA_FILE:/missing/pass"), KEYS[0]),
        (
            ("STENCIL_CLOUD_URL", "http://far.example"),
            "STENCIL_CLOUD_URL",
        ),
        (
            ("STENCIL_SPOTLIGHT_URL", "ftp://x"),
            "STENCIL_SPOTLIGHT_URL",
        ),
    ] {
        let why = read(&[key, bad]).err().unwrap();
        assert!(why.contains(name), "{why}");
        assert!(!why.contains(bad.1) && !why.contains(VALUE), "{why}");
    }
    let locked = || Err("the keychain is locked".to_owned());
    assert!(read_with(&[(KEYCHAIN, "on")], &locked).is_err());
}

#[test]
fn each_use_has_its_own_switch() {
    let uses = |set: &[(&str, &str)]| {
        let pass = read(&[&[(KEYS[1], VALUE)], set].concat())
            .ok()
            .unwrap()
            .unwrap();
        let web = pass.web(Arc::new(|_| {}), Notice::new(|_| {}));
        (pass.judgment, web.relevance.is_some(), web.search.is_some())
    };
    assert_eq!(uses(&[]), (true, true, true));
    assert_eq!(uses(&[(JUDGMENT, "0")]), (false, true, true));
    assert_eq!(uses(&[(SPOTLIGHT, "off")]), (true, false, true));
    assert_eq!(uses(&[(SEARCH, "FALSE")]), (true, true, false));
    assert_eq!(uses(&[(SEARCH, "1")]), (true, true, true));
    let wait = |ms| {
        read(&[(KEYS[1], VALUE), (WAIT, ms)])
            .ok()
            .unwrap()
            .unwrap()
            .wait
    };
    assert_eq!(wait("300"), Duration::from_millis(300));
    for bad in ["0", "60001", "soon"] {
        assert_eq!(wait(bad), USUAL_WAIT);
    }
}

mod reranking {
    use super::*;
    use psys_cognition::mind::{claim::Moment, recall::Support};
    use psys_mock_gateway::{MockGateway, Reply, lanes};
    use psys_outlets::{
        Owner,
        budget::{Deferred, Settle, Task},
        judgment::{JudgmentQuestion, JudgmentResponse},
    };
    use std::num::NonZeroUsize;

    struct Nobody;
    impl JudgmentProvider for Nobody {
        fn model_path(&self) -> &str {
            "nobody"
        }
        fn batch_cap(&self) -> NonZeroUsize {
            NonZeroUsize::MIN
        }
        fn send<'a>(
            &'a self,
            _: &'a [JudgmentQuestion],
            _: &'a Cancel,
        ) -> BoxFuture<'a, JudgmentResponse> {
            panic!("a slow model never orders memories")
        }
    }
    impl Allowance for Nobody {
        fn admit(self: Arc<Self>, _: Task) -> Result<Box<dyn Settle>, Deferred> {
            struct Free;
            impl Settle for Free {
                fn settle(
                    self: Box<Self>,
                    _: psys_outlets::budget::Charge,
                    _: psys_outlets::budget::Completion,
                ) {
                }
            }
            Ok(Box::new(Free))
        }
    }

    struct Local;
    impl Judge for Local {
        fn score<'a>(
            &'a self,
            _: &'a str,
            texts: &'a [String],
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
            let scores = texts.iter().map(|_| 0.5).collect();
            Box::pin(async { Ok(scores) })
        }
    }

    /// A model that reads no memory of this test, such as an English one.
    struct Foreign;
    impl Judge for Foreign {
        fn score<'a>(
            &'a self,
            _: &'a str,
            _: &'a [String],
            _: &'a Cancel,
        ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
            panic!("its scores mean nothing")
        }
        fn reads(&self, _: &str, _: &[Passage]) -> bool {
            false
        }
    }

    async fn order(server: &MockGateway, local: bool) -> Result<Vec<f32>, PortError> {
        let local = local.then(|| Arc::new(Local) as Arc<dyn Judge>);
        ranked(&reranker(server, local), None).await
    }

    fn reranker(server: &MockGateway, local: Option<Arc<dyn Judge>>) -> Arc<dyn Judge> {
        at(&server.base_url(), local)
    }

    fn at(url: &str, local: Option<Arc<dyn Judge>>) -> Arc<dyn Judge> {
        let pass = read(&[(KEYS[1], VALUE), ("STENCIL_CLOUD_URL", url)]);
        let pass = pass.ok().unwrap().unwrap();
        let judge = pass
            .judge(
                Arc::new(Nobody),
                Arc::new(Nobody),
                Arc::new(|_| {}),
                &Notice::new(|_| {}),
            )
            .unwrap();
        let models = RecallModels {
            judge: local,
            ..RecallModels::default()
        };
        pass.rerank(models, judge, None).judge.unwrap()
    }

    /// Scores that count for `left` more, or for an unknown time.
    async fn ranked(judge: &Arc<dyn Judge>, left: Option<Duration>) -> Result<Vec<f32>, PortError> {
        assert_eq!(judge.candidate_limit(), 32);
        let owner = Owner::new("a", "b", "c").unwrap();
        let mut query = Query::new(&owner, "Where is the cat?", Moment(1));
        query.score_by = left.map(|left| std::time::Instant::now() + left);
        let passages: Vec<_> = (0..32)
            .map(|n| Passage {
                text: format!("Passage {n}"),
                support: Support::Itself,
            })
            .collect();
        let scores = judge.score_recall(&query, &passages, &[]).await?;
        Ok(scores.into_iter().filter_map(|s| s.score).collect())
    }

    #[tokio::test]
    async fn the_pass_orders_all_memories_in_one_request() {
        for local in [true, false] {
            let server = MockGateway::answering(|r| {
                lanes::stencil(r, |_, _| Some(vec![0.75, 0.25]), |_| 0.0)
            });
            assert_eq!(order(&server, local).await, Ok(vec![0.75; 32]));
            assert_eq!(server.requests().len(), 1);
        }
    }

    #[tokio::test]
    async fn the_local_model_takes_over_at_once() {
        for reply in [
            || Reply::Limited(30),
            || Reply::Status(402, "{}".into()),
            || Reply::Status(200, "prose".into()),
            || Reply::Hold(vec![]),
        ] {
            let server = MockGateway::answering(move |_| reply());
            let started = std::time::Instant::now();
            assert_eq!(order(&server, true).await, Ok(vec![0.5; 32]));
            // A search may have used a second of the second and a half before,
            // and scores count for 350 ms more. A busy computer adds a little.
            assert!(started.elapsed() < Duration::from_millis(600));
        }
        let server = MockGateway::answering(|_| Reply::Limited(30));
        assert!(order(&server, false).await.is_err());
    }

    /// The default model of this computer reads Korean, so nothing that happens
    /// to the pass may leave Korean memories in the order they came in.
    #[tokio::test]
    async fn korean_memories_are_ordered_here_while_the_pass_is_away() {
        /// Likes memories that share a word with the question.
        struct Korean;
        impl Judge for Korean {
            fn score<'a>(
                &'a self,
                question: &'a str,
                texts: &'a [String],
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
                let fits = |text: &String| text.contains(&question[..9]);
                let scores = texts.iter().map(|text| f32::from(fits(text))).collect();
                Box::pin(async { Ok(scores) })
            }
        }
        let owner = Owner::new("a", "b", "c").unwrap();
        let passages = ["콩이는 산책했다.", "고양이는 잔다."].map(|text| Passage {
            text: text.into(),
            support: Support::Itself,
        });
        // Nobody listens at the first address. The others answer badly or never.
        let replies: [fn() -> Reply; 4] = [
            || Reply::Limited(30),
            || Reply::Status(503, "{}".into()),
            || Reply::Status(200, "prose".into()),
            || Reply::Hold(vec![]),
        ];
        let servers = replies.map(|reply| MockGateway::answering(move |_| reply()));
        let mut places = vec!["http://127.0.0.1:1".to_owned()];
        places.extend(servers.iter().map(MockGateway::base_url));
        for place in places {
            let judge = at(&place, Some(Arc::new(Korean)));
            assert!(judge.reads("고양이는 어디 있어?", &passages));
            // The first question meets the outage, the second one the rest after it.
            for _ in 0..2 {
                let mut query = Query::new(&owner, "고양이는 어디 있어?", Moment(1));
                let left = Duration::from_millis(1300);
                query.score_by = Some(std::time::Instant::now() + left);
                let scores = judge.score_recall(&query, &passages, &[]).await.unwrap();
                let scores: Vec<_> = scores.into_iter().map(|score| score.score).collect();
                assert_eq!(scores, [Some(0.0), Some(1.0)], "{place}");
                assert!(
                    std::time::Instant::now() < query.score_by.unwrap(),
                    "{place}"
                );
            }
        }
    }

    fn slow(millis: u64) -> MockGateway {
        MockGateway::answering(move |r| {
            std::thread::sleep(Duration::from_millis(millis));
            lanes::stencil(r, |_, _| Some(vec![0.75, 0.25]), |_| 0.0)
        })
    }

    #[tokio::test]
    async fn a_usual_answer_of_the_pass_is_not_cut_by_a_quick_local_one() {
        let server = slow(700);
        let judge = reranker(&server, Some(Arc::new(Local)));
        let left = Some(Duration::from_millis(1300));
        assert_eq!(ranked(&judge, left).await, Ok(vec![0.75; 32]));
    }

    #[tokio::test]
    async fn a_silent_pass_leaves_the_local_order_while_it_still_counts() {
        let server = MockGateway::answering(|_| Reply::Hold(vec![]));
        let judge = reranker(&server, Some(Arc::new(Local)));
        let left = Duration::from_millis(1300);
        for _ in 0..2 {
            let started = std::time::Instant::now();
            assert_eq!(ranked(&judge, Some(left)).await, Ok(vec![0.5; 32]));
            assert!(started.elapsed() < left);
        }
        // It rests after the first silence.
        assert_eq!(server.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_model_that_cannot_read_the_memories_is_never_asked() {
        let left = Some(Duration::from_millis(1300));
        let server = slow(0);
        let judge = reranker(&server, Some(Arc::new(Foreign)));
        assert_eq!(ranked(&judge, left).await, Ok(vec![0.75; 32]));
        // Recall then keeps the order it had.
        let server = MockGateway::answering(|_| Reply::Limited(30));
        let judge = reranker(&server, Some(Arc::new(Foreign)));
        assert!(ranked(&judge, left).await.is_err());
    }
}
