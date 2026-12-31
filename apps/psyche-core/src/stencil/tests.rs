// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use std::os::unix::fs::PermissionsExt;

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
        let web = pass.web();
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
        fn reserve_judgments(&self) {
            panic!("memory keeps its whole allowance")
        }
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

    async fn order(server: &MockGateway, local: bool) -> Result<Vec<f32>, PortError> {
        let url = server.base_url();
        let pass = read(&[(KEYS[1], VALUE), ("STENCIL_CLOUD_URL", &url)]);
        let pass = pass.ok().unwrap().unwrap();
        let judge = pass.judge(Arc::new(Nobody), Arc::new(Nobody)).unwrap();
        let models = RecallModels {
            embed: None,
            judge: local.then(|| Arc::new(Local) as _),
        };
        let judge = pass.rerank(models, judge).judge.unwrap();
        assert_eq!(judge.candidate_limit(), 32);
        let owner = Owner::new("a", "b", "c").unwrap();
        let query = Query::new(&owner, "Where is the cat?", Moment(1));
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
}
