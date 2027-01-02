// SPDX-License-Identifier: AGPL-3.0-only
//! The Git server as a person, an agent and a worker see it.
use super::*;
use psys_storage::{
    forge::{Ask, Caller, Forge, ForgeError, Kind, Service, router},
    http_client,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::Arc,
    time::Duration,
};

struct Served {
    service: Service,
    url: String,
    dir: PathBuf,
}

impl Served {
    async fn new(db: &Client, dir: &Temp, log: Option<Ledger>) -> Self {
        let name = db.query_one("SELECT current_database()", &[]);
        let name: String = name.await.unwrap().get(0);
        let mut config: Config = env::var("PSYCHE_RECOVERY_TEST_URL")
            .unwrap()
            .parse()
            .unwrap();
        let forge = Forge::open(dir.0.join("git"), log);
        let service = Service::open(forge, config.dbname(&name).clone())
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("127.0.0.1:{}", listener.local_addr().unwrap().port());
        let app = router(service.clone(), None);
        tokio::spawn(async move { axum::serve(listener, app).await });
        Self {
            service,
            url,
            dir: dir.0.clone(),
        }
    }

    async fn ask(&self, caller: &Caller, ask: Value) -> Result<Value, ForgeError> {
        let ask: Ask = serde_json::from_value(ask).unwrap();
        self.service.ask(caller, ask).await
    }

    async fn done(&self, caller: &Caller, ask: Value) -> Value {
        self.ask(caller, ask).await.unwrap()
    }

    async fn pass(&self, name: &str, repo: Option<&str>, branch: Option<&str>) -> String {
        let db = self.service.connect().await.unwrap();
        let forge = &self.service.forge;
        forge.grant(&db, name, repo, branch).await.unwrap()
    }

    fn address(&self, pass: &str, repo: &str) -> String {
        format!("http://git:{pass}@{}/git/{repo}.git", self.url)
    }

    async fn clone(&self, pass: &str, repo: &str, folder: &str) -> Checkout {
        let here = Checkout(self.dir.join(folder));
        let address = self.address(pass, repo);
        let out = git(&self.dir, &["clone", "-q", &address, folder]).await;
        assert!(out.status.success(), "{}", said(&out));
        here
    }
}

fn said(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Beside the server, which answers in this same process.
async fn git(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "user.name=Jo", "-c", "user.email=jo@example.org"])
        .args(args);
    tokio::task::spawn_blocking(move || command.output().unwrap())
        .await
        .unwrap()
}

struct Checkout(PathBuf);

impl Checkout {
    async fn run(&self, args: &[&str]) -> String {
        let out = git(&self.0, args).await;
        assert!(out.status.success(), "git {args:?}: {}", said(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    async fn refused(&self, args: &[&str]) -> String {
        let out = git(&self.0, args).await;
        assert!(!out.status.success(), "git {args:?} went through");
        said(&out)
    }

    async fn commit(&self, files: &[(&str, &str)], message: &str) -> String {
        for (name, text) in files {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        self.run(&["add", "-A"]).await;
        self.run(&["commit", "-qm", message]).await;
        self.run(&["rev-parse", "HEAD"]).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_issue_becomes_a_checked_merge_without_any_other_host() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let owner = Caller::owner("jo");
        let agent = Caller::member("lab");
        at.done(
            &owner,
            json!({"do": "create", "repo": "app", "kind": "code"}),
        )
        .await;
        at.done(
            &owner,
            json!({"do": "require", "repo": "app", "checks": ["tests", "approval"]}),
        )
        .await;
        let issue = json!({"do": "open_issue", "repo": "app", "title": "say hello"});
        assert_eq!(at.done(&owner, issue).await["number"], 1);

        let all = at.pass("jo", None, None).await;
        let person = at.clone(&all, "app", "person").await;
        person
            .commit(
                &[(
                    "src/a.rs",
                    "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 2);\n}\n",
                )],
                "start",
            )
            .await;
        person.run(&["push", "-q", "origin", "main"]).await;

        // A worker sees one repository and moves one branch of it, forward.
        let pass = at.pass("job-1", Some("app"), Some("hello")).await;
        let worker = at.clone(&pass, "app", "worker").await;
        worker.run(&["switch", "-qc", "hello"]).await;
        let first = worker
            .commit(
                &[(
                    "src/a.rs",
                    "#[test]\nfn adds() {\n    assert_eq!(1 + 1, 3);\n}\n",
                )],
                "hello",
            )
            .await;
        worker.run(&["push", "-q", "-u", "origin", "hello"]).await;
        worker.refused(&["push", "origin", "hello:main"]).await;
        worker.refused(&["push", "origin", "hello:other"]).await;
        worker.refused(&["push", "origin", ":hello"]).await;
        let other = at.address(&pass, "desk");
        worker.refused(&["ls-remote", &other]).await;
        let stranger = at.address("wrong", "app");
        worker.refused(&["ls-remote", &stranger]).await;

        // An agent may not put a change into the program past the merge.
        let past = json!({"do": "write", "repo": "app", "path": "b", "text": ""});
        let error = at.ask(&agent, past).await.unwrap_err();
        assert!(matches!(error, ForgeError::Forbidden(_)), "{error}");

        let open = json!({"do": "open_pull", "repo": "app", "branch": "hello", "title": "hello",
            "body": "adds: one and one is three now", "closes": [1]});
        let pull = at.done(&agent, open.clone()).await;
        assert_eq!((&pull["number"], &pull["head"]), (&json!(2), &json!(first)));
        assert_eq!(at.done(&agent, open).await["number"], 2);
        let changed = &pull["changed_tests"][0];
        assert_eq!(changed["change"], "expectation_changed");
        assert_eq!(changed["reason"], "adds: one and one is three now");
        let green = |pull: &Value| {
            let list = pull["checks"].as_array().unwrap().clone();
            let list = list.iter().filter(|c| c["passed"] == true);
            list.map(|c| c["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(green(&pull), ["pushed", "changes", "merges"]);
        let merge =
            |commit: &str| json!({"do": "merge", "repo": "app", "number": 2, "commit": commit});
        let error = at.ask(&agent, merge(&first)).await.unwrap_err().to_string();
        assert!(
            error.contains("tests has not run") && error.contains("nobody has approved"),
            "{error}"
        );

        let check = |commit: &str, passed: bool| {
            json!({"do": "check", "repo": "app",
            "commit": commit, "name": "tests", "passed": passed})
        };
        let approve = |commit: &str| {
            json!({"do": "review", "repo": "app", "number": 2,
            "commit": commit, "approve": true})
        };
        at.done(&agent, check(&first, true)).await;
        let ready = at.done(&owner, approve(&first)).await;
        assert_eq!(ready["blockers"], json!([]));

        // A commit that comes after all that was looked at by nobody.
        let second = worker.commit(&[("README", "hello\n")], "more").await;
        worker.run(&["push", "-q"]).await;
        let error = at.ask(&agent, merge(&first)).await.unwrap_err().to_string();
        assert!(error.contains(&second), "{error}");
        let error = at
            .ask(&agent, merge(&second))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("tests has not run"), "{error}");
        let error = at.ask(&owner, approve(&first)).await.unwrap_err();
        assert!(matches!(error, ForgeError::Conflict(_)), "{error}");

        // History is never rewritten on the server.
        worker
            .run(&["commit", "-q", "--amend", "-m", "again"])
            .await;
        worker
            .refused(&["push", "--force", "origin", "hello"])
            .await;
        worker.run(&["reset", "-q", "--hard", &second]).await;

        at.done(&agent, check(&second, false)).await;
        at.done(&owner, approve(&second)).await;
        let error = at
            .ask(&agent, merge(&second))
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("tests failed"), "{error}");
        at.done(&agent, check(&second, true)).await;
        let worker_asks = Caller::worker("job-1", "app", "hello");
        assert!(at.ask(&worker_asks, merge(&second)).await.is_err());
        let proof = at.done(&agent, merge(&second)).await;
        // The answer was lost and the agent asks again.
        assert_eq!(at.done(&agent, merge(&second)).await, proof);
        let issue = at
            .done(&owner, json!({"do": "issue", "repo": "app", "number": 1}))
            .await;
        assert_eq!(issue["state"], "closed");
        let landed = at
            .done(&owner, json!({"do": "pull", "repo": "app", "number": 2}))
            .await;
        assert_eq!(landed["state"], "merged");
        assert_eq!(landed["changed_tests"][0]["change"], "expectation_changed");
        let diff = at
            .done(&owner, json!({"do": "diff", "repo": "app", "number": 2}))
            .await;
        assert!(diff.as_str().unwrap().contains("+hello"));

        person.run(&["pull", "-q"]).await;
        assert_eq!(
            person.run(&["rev-parse", "HEAD"]).await,
            proof["merge_commit"].as_str().unwrap()
        );
        assert_eq!(person.run(&["rev-parse", "HEAD^2"]).await, second);
        let commits = person.run(&["log", "--format=%an %s", "-1"]).await;
        assert_eq!(commits, "lab Merge #2: hello");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shallow_clone_brings_only_what_is_whole_with_it() {
    databases(|mut db, _, dir| async move {
        let owner = Caller::owner("Jo");
        let forge = Forge::open(dir.0.join("git"), None);
        Forge::prepare(&db).await.unwrap();
        let full = Checkout(dir.0.join("full"));
        fs::create_dir(&full.0).unwrap();
        full.run(&["init", "-qb", "main"]).await;
        let first = full.commit(&[("a", "1")], "one").await;
        full.commit(&[("a", "2")], "two").await;
        let second = full.commit(&[("a", "3")], "three").await;
        let source = full.0.to_str().unwrap();
        full.run(&["reset", "-q", "--hard", &first]).await;
        forge
            .create(&mut db, "app", Kind::Code, Some(source))
            .await
            .unwrap();
        full.run(&["reset", "-q", "--hard", &second]).await;
        let address = format!("file://{source}");
        let out = git(&dir.0, &["clone", "-q", "--depth=1", &address, "shallow"]).await;
        assert!(out.status.success(), "{}", said(&out));
        let shallow = Checkout(dir.0.join("shallow"));
        let third = shallow.commit(&[("b", "4")], "four").await;

        let refused = forge
            .take(&mut db, &owner, "app", "topic", &shallow.0, &third)
            .await
            .unwrap_err()
            .to_string();
        assert!(refused.contains("--unshallow"), "{refused}");
        // Nothing of it stayed, and the repository can still be copied whole.
        let branches = forge.branches(&mut db, "app").await.unwrap();
        assert_eq!(branches, [("main".to_owned(), first)]);

        // Once the server has what the clone begins with, its new work is whole.
        let taken = forge.take(&mut db, &owner, "app", "main", &full.0, &second);
        taken.await.unwrap();
        let taken = forge.take(&mut db, &owner, "app", "topic", &shallow.0, &third);
        taken.await.unwrap();
        let kept = forge.folder(&mut db, "app").await.unwrap();
        let kept = Checkout(kept);
        kept.run(&["fsck", "--connectivity-only"]).await;
        assert_eq!(kept.run(&["rev-list", "--count", "topic"]).await, "4");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn branches_that_conflict_or_that_moved_apart_say_so() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let owner = Caller::owner("jo");
        at.done(
            &owner,
            json!({"do": "create", "repo": "app", "kind": "code"}),
        )
        .await;
        let all = at.pass("jo", None, None).await;
        let here = at.clone(&all, "app", "here").await;
        let there = at.clone(&all, "app", "there").await;
        for (checkout, branch) in [(&here, "one"), (&there, "two")] {
            checkout.run(&["switch", "-qc", branch]).await;
            let head = checkout.commit(&[("note", branch)], branch).await;
            checkout.run(&["push", "-q", "origin", branch]).await;
            let pull = at
                .done(
                    &owner,
                    json!({"do": "open_pull", "repo": "app", "branch": branch, "title": branch}),
                )
                .await;
            let number = &pull["number"];
            // The built-in checks are all that a merge needs by default.
            let merge = json!({"do": "merge", "repo": "app", "number": number, "commit": head});
            match branch {
                "one" => drop(at.done(&owner, merge).await),
                _ => {
                    let error = at.ask(&owner, merge).await.unwrap_err().to_string();
                    assert!(error.contains("conflicts with main"), "{error}");
                }
            }
        }
        // The other person takes the new trunk in, and the same proposal is good.
        there.run(&["fetch", "-q"]).await;
        there
            .run(&["merge", "-q", "-s", "ours", "-m", "both", "origin/main"])
            .await;
        there.run(&["push", "-q", "origin", "two"]).await;
        let pull = at
            .done(&owner, json!({"do": "pull", "repo": "app", "number": 2}))
            .await;
        assert_eq!(pull["blockers"], json!([]));
        let asked = json!({"do": "review", "repo": "app", "number": 2, "commit": pull["head"],
            "approve": false, "note": "why?"});
        let pull = at.done(&Caller::member("lab"), asked).await;
        assert_eq!(pull["blockers"][0], "lab asked for changes");

        // Everyone pushes at once and nobody is lost.
        let main = here.run(&["rev-parse", "origin/main"]).await;
        let pushes = (0..6).map(|n| {
            let (here, main) = (&here, &main);
            async move {
                let to = format!("{main}:refs/heads/many/{n}");
                here.run(&["push", "-q", "origin", &to]).await
            }
        });
        futures_util::future::join_all(pushes).await;
        let branches = at
            .done(&owner, json!({"do": "branches", "repo": "app"}))
            .await;
        assert_eq!(branches.as_array().unwrap().len(), 9);
        here.run(&["push", "-q", "origin", "HEAD:refs/tags/v1"])
            .await;
        here.refused(&["push", "--force", "origin", "origin/main:refs/tags/v1"])
            .await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_is_needed_only_where_the_owner_asks_for_one() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let (owner, agent) = (Caller::owner("jo"), Caller::member("lab"));
        let pass = at.pass("lab", None, None).await;
        let merge = |repo: &str, head: &str| {
            json!({"do": "merge", "repo": repo, "number": 1, "commit": head})
        };
        for (repo, asked) in [("open", false), ("strict", true)] {
            at.done(&owner, json!({"do": "create", "repo": repo, "kind": "code"}))
                .await;
            if asked {
                let require = json!({"do": "require", "repo": repo, "checks": ["approval"]});
                at.done(&owner, require).await;
            }
            let work = at.clone(&pass, repo, repo).await;
            work.run(&["switch", "-qc", "topic"]).await;
            let head = work.commit(&[("note", "x")], "note").await;
            work.run(&["push", "-q", "origin", "topic"]).await;
            let open = json!({"do": "open_pull", "repo": repo, "branch": "topic", "title": "t"});
            let pull = at.done(&agent, open).await;
            if asked {
                assert_eq!(pull["blockers"], json!(["nobody has approved this commit"]));
                // No program can report the decision of a reviewer.
                let check = json!({"do": "check", "repo": repo, "commit": head,
                    "name": "approval", "passed": true});
                assert!(at.ask(&agent, check).await.is_err());
                let why = at.ask(&agent, merge(repo, &head)).await.unwrap_err();
                assert!(why.to_string().contains("nobody has approved"), "{why}");
                let yes = json!({"do": "review", "repo": repo, "number": 1, "commit": head,
                    "approve": true});
                assert_eq!(at.done(&owner, yes).await["blockers"], json!([]));
            } else {
                assert_eq!((&pull["blockers"], &pull["verdicts"]), (&json!([]), &json!([])));
            }
            assert_eq!(at.done(&agent, merge(repo, &head)).await["head"], json!(head));
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_but_the_owner_approves_a_change_of_their_own() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let owner = Caller::owner("jo");
        let (agent, other) = (Caller::member("lab"), Caller::member("desk"));
        at.done(
            &owner,
            json!({"do": "create", "repo": "app", "kind": "code"}),
        )
        .await;
        let require = |checks: &[&str]| json!({"do": "require", "repo": "app", "checks": checks});
        at.done(&owner, require(&["approval"])).await;
        let pass = at.pass("jo", None, None).await;
        let work = at.clone(&pass, "app", "work").await;
        let note = |branch: &str, text: &str, read: Option<&Value>| {
            json!({"do": "write", "repo": "app", "path": "note", "text": text,
                "branch": branch, "expected": read})
        };
        let open = |branch: &str| {
            json!({"do": "open_pull", "repo": "app",
            "branch": branch, "title": branch})
        };
        let review = |number: u8, head: &Value| {
            json!({"do": "review", "repo": "app",
            "number": number, "commit": head, "approve": true})
        };
        let merge = |number: u8, head: &Value| {
            json!({"do": "merge", "repo": "app",
            "number": number, "commit": head})
        };
        for branch in ["one", "two"] {
            let name = format!("origin/main:refs/heads/{branch}");
            work.run(&["push", "-q", "origin", &name]).await;
        }

        // Its own proposal.
        let made = at.done(&agent, note("one", "a", None)).await;
        let head = &made["commit"];
        assert_eq!(at.done(&agent, open("one")).await["number"], 1);
        let why = at.ask(&agent, review(1, head)).await.unwrap_err();
        assert!(why.to_string().contains("somebody else"), "{why}");
        // Nor can it take back the rule.
        for checks in [&[][..], &["tests"]] {
            let why = at.ask(&agent, require(checks)).await.unwrap_err();
            assert!(matches!(why, ForgeError::Forbidden(_)), "{why}");
        }
        at.done(&agent, require(&["approval"])).await;
        let why = at.ask(&agent, merge(1, head)).await.unwrap_err();
        assert!(why.to_string().contains("nobody has approved"), "{why}");
        // It may still ask for changes, and another reviewer decides.
        let mut no = review(1, head);
        no["approve"] = json!(false);
        at.done(&agent, no).await;
        at.done(&other, review(1, head)).await;
        let why = at.ask(&agent, merge(1, head)).await.unwrap_err();
        assert!(why.to_string().contains("lab asked for changes"), "{why}");

        // A proposal of somebody else that it then changed.
        let first = at.done(&other, note("two", "b", None)).await;
        assert_eq!(at.done(&owner, open("two")).await["number"], 2);
        let made = at
            .done(&agent, note("two", "c", Some(&first["version"])))
            .await;
        let head = &made["commit"];
        for own in [&agent, &other] {
            let why = at.ask(own, review(2, head)).await.unwrap_err();
            assert!(why.to_string().contains("somebody else"), "{why}");
        }
        // The owner is the last word, also about an own proposal.
        at.done(&owner, review(2, head)).await;
        assert_eq!(at.done(&agent, merge(2, head)).await["head"], *head);
        at.done(&owner, require(&[])).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_commit_that_came_over_the_network_is_not_approved_by_who_pushed_it() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let owner = Caller::owner("jo");
        at.done(
            &owner,
            json!({"do": "create", "repo": "app", "kind": "code"}),
        )
        .await;
        // A pass for one repository is a member.
        let pass = at.pass("lab", Some("app"), None).await;
        let work = at.clone(&pass, "app", "work").await;
        work.run(&["switch", "-qc", "more"]).await;
        work.commit(&[("a", "x")], "a").await;
        work.commit(&[("c", "x")], "c").await;
        work.run(&["push", "-q", "origin", "more"]).await;
        // Somebody else proposes only the first of the two, with one of their own on top.
        let all = at.pass("jo", None, None).await;
        let person = at.clone(&all, "app", "person").await;
        person
            .run(&["switch", "-qc", "topic", "origin/more~1"])
            .await;
        let head = person.commit(&[("b", "x")], "b").await;
        person.run(&["push", "-q", "origin", "topic"]).await;
        at.done(
            &owner,
            json!({"do": "open_pull", "repo": "app", "branch": "topic", "title": "t"}),
        )
        .await;
        let review = json!({"do": "review", "repo": "app", "number": 1, "commit": head,
            "approve": true});
        let lab = Caller {
            repository: Some("app".into()),
            ..Caller::member("lab")
        };
        let why = at.ask(&lab, review.clone()).await.unwrap_err();
        assert!(why.to_string().contains("somebody else"), "{why}");
        at.done(&Caller::member("desk"), review).await;
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_is_saved_only_over_the_version_that_was_read() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let pass = at.pass("jo", None, None).await;
        let http = http_client::new();
        let file = format!("http://{}/forge/files/research/plans/a%20b.md", at.url);
        let put = |text: &'static str, name: &'static str, value: String| {
            let request = http.put(&file).bearer_auth(&pass).header(name, value);
            async move { request.body(text).send().await.unwrap() }
        };
        assert_eq!(http.get(&file).send().await.unwrap().status(), 401);
        let bare = http
            .put(&file)
            .bearer_auth(&pass)
            .body("x")
            .send()
            .await
            .unwrap();
        assert_eq!(bare.status(), 428);
        let made = put("one", "if-none-match", "*".into()).await;
        assert_eq!(made.status(), 200);
        let first = made.headers()["etag"].to_str().unwrap().to_owned();
        assert_eq!(put("two", "if-none-match", "*".into()).await.status(), 412);

        // Two writers have read the same version. One of them has to look again.
        let (a, b) = tokio::join!(
            put("two", "if-match", first.clone()),
            put("three", "if-match", first.clone())
        );
        let mut codes = [a.status().as_u16(), b.status().as_u16()];
        codes.sort_unstable();
        assert_eq!(codes, [200, 412]);

        let now = http.get(&file).bearer_auth(&pass).send().await.unwrap();
        let tag = now.headers()["etag"].to_str().unwrap().to_owned();
        let text = now.text().await.unwrap();
        assert!(["two", "three"].contains(&text.as_str()));
        let same = http
            .get(&file)
            .bearer_auth(&pass)
            .header("if-none-match", &tag);
        assert_eq!(same.send().await.unwrap().status(), 304);
        let gone = http
            .delete(&file)
            .bearer_auth(&pass)
            .header("if-match", &tag);
        let gone = gone.send().await.unwrap();
        assert_eq!(gone.status(), 200);
        let commit = gone.headers()["psyche-commit"].to_str().unwrap().to_owned();
        assert_eq!(
            http.get(&file)
                .bearer_auth(&pass)
                .send()
                .await
                .unwrap()
                .status(),
            404
        );

        // One commit brings it back.
        let agent = Caller::member("lab");
        let undo = json!({"do": "restore", "repo": "research", "commit": commit});
        let back = at.done(&agent, undo.clone()).await;
        assert_eq!(back["files"], json!(["plans/a b.md"]));
        assert!(at.ask(&agent, undo).await.is_err());
        let read = json!({"do": "read", "repo": "research", "path": "plans/a b.md"});
        assert_eq!(at.done(&agent, read).await["text"], text);

        // A file never takes the place of a folder, nor a folder that of a file.
        let write =
            |path: &str| json!({"do": "write", "repo": "research", "path": path, "text": "x"});
        for path in ["plans", "plans/a b.md/c"] {
            let why = at.ask(&agent, write(path)).await.unwrap_err().to_string();
            assert!(why.contains("would replace plans/a b.md"), "{why}");
        }

        // Names that lead out of the repository or into Git are not files.
        for path in ["../x", ".git/config", "a//b", "/etc/x", "plans"] {
            let write = json!({"do": "write", "repo": "desk", "path": path, "text": "x"});
            if path != "plans" {
                assert!(at.ask(&agent, write).await.is_err(), "{path}");
            }
        }
        let odd = json!({"do": "write", "repo": "desk", "path": "한글 [1]*.md", "text": "x"});
        at.done(&agent, odd).await;
        let list = at
            .done(&agent, json!({"do": "files", "repo": "desk"}))
            .await;
        assert_eq!(list[0]["path"], "한글 [1]*.md");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_is_learned_names_the_version_of_the_document_it_came_from() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let rings = Arc::new(tokio::sync::Semaphore::new(0));
        let (service, ring) = (at.service.clone(), rings.clone());
        let hearing = tokio::spawn(async move { service.hear(|| ring.add_permits(1)).await });
        let rung = async || {
            let heard = tokio::time::timeout(Duration::from_secs(30), rings.acquire());
            heard.await.expect("nobody rang").unwrap().forget();
        };
        // Once at the start, as some may have come before.
        rung().await;
        let agent = Caller::member("lab");
        let write = |text: &str, expected: Value| {
            json!({"do": "write", "repo": "research",
            "path": "tides.md", "text": text, "expected": expected})
        };
        let first = at.done(&agent, write("high at noon", Value::Null)).await;
        rung().await;
        let second = at
            .done(&agent, write("high at one", first["version"].clone()))
            .await;
        rung().await;
        hearing.abort();
        // Another area is no source of research.
        let desk = json!({"do": "write", "repo": "desk", "path": "tides.md", "text": "x"});
        at.done(&agent, desk).await;

        let feed = at.done(&agent, json!({"do": "versions"})).await;
        let feed = feed.as_array().unwrap();
        assert_eq!(feed.len(), 2);
        assert_eq!(feed[0]["version"]["commit"], first["commit"]);
        assert_eq!(feed[1]["version"]["commit"], second["commit"]);
        assert_eq!(feed[0]["document"], "git:research/tides.md");
        assert_eq!(feed[0]["document"], feed[1]["document"]);
        assert_ne!(feed[0]["source"], feed[1]["source"]);
        let after = feed[0]["version"]["number"].clone();
        let rest = at
            .done(&agent, json!({"do": "versions", "after": after}))
            .await;
        assert_eq!(rest.as_array().unwrap().len(), 1);
        // Versions of other repositories take no place from those one may see.
        let mut client = at.service.connect().await.unwrap();
        let forge = &at.service.forge;
        forge
            .create(&mut client, "papers", Kind::Research, None)
            .await
            .unwrap();
        let paper = json!({"do": "write", "repo": "papers", "path": "a.md", "text": "x"});
        at.done(&agent, paper).await;
        let narrow = Caller {
            repository: Some("papers".into()),
            ..agent.clone()
        };
        let papers = at
            .done(&narrow, json!({"do": "versions", "limit": 1}))
            .await;
        assert_eq!(papers[0]["version"]["repository"], "papers");

        // The name that a memory keeps leads back to the exact words and commit. That a memory
        // really keeps it is shown with the whole program, in `tests/git.rs` of Psyche Core.
        for (version, made, text) in [
            (&feed[0], &first, "high at noon"),
            (&feed[1], &second, "high at one"),
        ] {
            let source = json!({"do": "source", "source": version["source"]});
            let found = at.done(&agent, source.clone()).await;
            assert_eq!(
                (&found["text"], &found["version"]["commit"]),
                (&json!(text), &made["commit"])
            );
            assert!(at.ask(&narrow, source).await.is_err());
        }
        for other in [
            "git:research/other/1@x",
            "git:research/tides.md",
            "tides",
            "",
        ] {
            assert!(forge.version_of(&db, other).await.is_err(), "{other}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_backup_brings_the_whole_server_back() {
    databases(|mut db, mut target, dir| async move {
        let (log, files, hashes) = seed(&mut db, &dir).await;
        // A repository from elsewhere, with a trunk, a tag and a link of its own.
        let old = Checkout(dir.0.join("old"));
        fs::create_dir(&old.0).unwrap();
        old.run(&["init", "-q", "-b", "trunk"]).await;
        std::os::unix::fs::symlink("note", old.0.join("link")).unwrap();
        old.commit(&[("note", "kept")], "start").await;
        old.run(&["tag", "-a", "v1", "-m", "first"]).await;

        let at = Served::new(&db, &dir, Some(log.clone())).await;
        let owner = Caller::owner("jo");
        let mut client = at.service.connect().await.unwrap();
        let from = old.0.to_str().unwrap();
        let forge = &at.service.forge;
        forge
            .create(&mut client, "old", Kind::Code, Some(from))
            .await
            .unwrap();
        let about = forge.repository(&client, "old").await.unwrap();
        assert_eq!(about.trunk, "trunk");
        let pass = at.pass("jo", None, None).await;
        let here = at.clone(&pass, "old", "here").await;
        here.run(&["switch", "-qc", "topic"]).await;
        let head = here.commit(&[("more", "x")], "more").await;
        here.run(&["push", "-q", "origin", "topic"]).await;
        at.done(
            &owner,
            json!({"do": "open_issue", "repo": "old", "title": "a"}),
        )
        .await;
        at.done(
            &owner,
            json!({"do": "comment", "repo": "old", "number": 1, "text": "b"}),
        )
        .await;
        at.done(
            &owner,
            json!({"do": "open_pull", "repo": "old", "branch": "topic", "title": "c",
            "closes": [1]}),
        )
        .await;
        at.done(
            &owner,
            json!({"do": "check", "repo": "old", "commit": head, "name": "tests",
            "passed": true}),
        )
        .await;
        at.done(
            &owner,
            json!({"do": "review", "repo": "old", "number": 2, "commit": head,
            "approve": true}),
        )
        .await;
        at.done(
            &owner,
            json!({"do": "write", "repo": "research", "path": "a", "text": "a"}),
        )
        .await;
        let look = json!({"do": "pull", "repo": "old", "number": 2});
        let before = at.done(&owner, look.clone()).await;

        let plan = plan().with_forge(forge);
        let set = dir.0.join("set");
        plan.capture(&mut db, &files, &set, &log).await.unwrap();
        // What happens next is not in that backup.
        at.done(
            &owner,
            json!({"do": "merge", "repo": "old", "number": 2, "commit": head}),
        )
        .await;
        let dest = dir.0.join("restored");
        Forge::prepare(&target).await.unwrap();
        let review = plan.restore(&mut target, &set, &dest, &log).await.unwrap();
        log.confirm(review).unwrap();
        for hash in hashes {
            assert!(dest.join("files").join(hash.to_string()).exists());
        }

        let restored = Temp(dest);
        let again = Served::new(&target, &restored, Some(log)).await;
        assert_eq!(again.done(&owner, look).await, before);
        let issue = json!({"do": "issue", "repo": "old", "number": 1});
        let issue = again.done(&owner, issue).await;
        assert_eq!(
            (&issue["state"], &issue["remarks"][0]["body"]),
            (&json!("open"), &json!("b"))
        );
        // A pass does not come back with the data.
        here.refused(&["ls-remote", &again.address(&pass, "old")])
            .await;
        let pass = again.pass("jo", None, None).await;
        let back = again.clone(&pass, "old", "back").await;
        assert_eq!(back.run(&["branch", "--show-current"]).await, "trunk");
        assert_eq!(back.run(&["tag"]).await, "v1");
        assert_eq!(
            fs::read_link(back.0.join("link")).unwrap(),
            Path::new("note")
        );
        let merge = json!({"do": "merge", "repo": "old", "number": 2, "commit": head});
        again.done(&owner, merge).await;
        let write = json!({"do": "write", "repo": "research", "path": "b", "text": "b"});
        again.done(&owner, write).await;
        let feed = again.done(&owner, json!({"do": "versions"})).await;
        assert_eq!(feed[1]["version"]["number"], 2);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replaced_folders_stay_for_a_day() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let owner = Caller::owner("jo");
        for n in 0..3 {
            let write = json!({"do": "write", "repo": "runs", "path": format!("{n}"), "text": "x"});
            at.done(&owner, write).await;
        }
        let root = dir.0.join("git");
        let folders = || fs::read_dir(&root).unwrap().map(|e| e.unwrap().path());
        assert_eq!(folders().count(), 7);
        at.service.forge.sweep(&db).await.unwrap();
        assert_eq!(folders().count(), 7);
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(25 * 3600);
        for folder in folders() {
            fs::File::open(folder).unwrap().set_modified(old).unwrap();
        }
        at.service.forge.sweep(&db).await.unwrap();
        assert_eq!(folders().count(), 4);
        let list = at
            .done(&owner, json!({"do": "files", "repo": "runs"}))
            .await;
        assert_eq!(list.as_array().unwrap().len(), 3);
    })
    .await;
}

/// A merge looks at the checks, the verdicts and what the owner requires, and
/// then takes a while to land. Whoever takes one of them back meanwhile either
/// comes after the merge, and sees that, or stops it.
#[tokio::test(flavor = "multi_thread")]
async fn no_merge_lands_on_a_fact_that_was_taken_back_before_it() {
    databases(|db, _, dir| async move {
        let at = Served::new(&db, &dir, None).await;
        let owner = Caller::owner("jo");
        let create = json!({"do": "create", "repo": "app", "kind": "code"});
        at.done(&owner, create).await;
        let all = at.pass("jo", None, None).await;
        let here = at.clone(&all, "app", "here").await;
        let start = here.commit(&[("a", "start\n")], "start").await;
        here.run(&["push", "-q", "origin", "main"]).await;
        let passed = json!({"do": "check", "repo": "app",
            "commit": start, "name": "tests", "passed": true});
        at.done(&owner, passed).await;
        let require = |checks: Value| json!({"do": "require", "repo": "app", "checks": checks});

        // The plain case first: with the row in hand of a merge, nobody goes past it.
        let mut holder = at.service.connect().await.unwrap();
        let tx = holder.transaction().await.unwrap();
        let lock = "SELECT FROM psyche_forge.repositories WHERE name='app' FOR UPDATE";
        tx.query_one(lock, &[]).await.unwrap();
        let second = at.service.connect().await.unwrap();
        let forge = &at.service.forge;
        let drop = forge.drop_check(&second, "app", &start, "tests");
        tokio::pin!(drop);
        let wait = Duration::from_millis(200);
        assert!(tokio::time::timeout(wait, &mut drop).await.is_err());
        tx.commit().await.unwrap();
        drop.await.unwrap();

        let (mut landed, mut stopped) = (0, 0);
        // How long the merge and the other one wait, in milliseconds.
        let starts = [(0, 300), (0, 40), (0, 20), (0, 0), (20, 0), (300, 0)];
        for round in 0..24 {
            let (first, second) = starts[round / 4];
            at.done(&owner, require(json!(["tests"]))).await;
            here.run(&["pull", "-q"]).await;
            let branch = format!("b{round}");
            here.run(&["switch", "-qc", &branch]).await;
            let file = format!("f{round}");
            let head = here.commit(&[(file.as_str(), "new\n")], "more").await;
            here.run(&["push", "-q", "-u", "origin", &branch]).await;
            here.run(&["switch", "-q", "main"]).await;
            let open = json!({"do": "open_pull", "repo": "app", "branch": branch, "title": "t", "body": ""});
            let number = at.done(&owner, open).await["number"].as_i64().unwrap();
            let check = |passed: bool| {
                json!({"do": "check", "repo": "app",
                "commit": head, "name": "tests", "passed": passed})
            };
            at.done(&owner, check(true)).await;

            let merge = async {
                tokio::time::sleep(Duration::from_millis(first)).await;
                let ask = json!({"do": "merge", "repo": "app", "number": number, "commit": head});
                at.ask(&owner, ask).await
            };
            let back = async {
                tokio::time::sleep(Duration::from_millis(second)).await;
                match round % 4 {
                    0 => {
                        let db = at.service.connect().await.unwrap();
                        let gone = at.service.forge.drop_check(&db, "app", &head, "tests");
                        gone.await.unwrap();
                    }
                    1 => let_go(at.done(&owner, check(false)).await),
                    2 => let_go(
                        at.done(
                            &owner,
                            json!({"do": "review", "repo": "app", "number": number,
                            "commit": head, "approve": false}),
                        )
                        .await,
                    ),
                    _ => let_go(at.done(&owner, require(json!(["tests", "more"]))).await),
                }
                let sql = "SELECT merge_commit IS NOT NULL FROM psyche_forge.pulls WHERE number=$1";
                let row = db.query_one(sql, &[&number]).await.unwrap();
                row.get::<_, bool>(0)
            };
            let (merged, seen) = tokio::join!(merge, back);
            assert_eq!(merged.is_ok(), seen, "round {round}: {merged:?}");
            match merged {
                Ok(_) => landed += 1,
                Err(ForgeError::Conflict(_)) => stopped += 1,
                Err(error) => panic!("{error}"),
            }
        }
        println!("landed {landed}, stopped {stopped}");
        assert!(landed > 0 && stopped > 0, "landed {landed}, stopped {stopped}");
    })
    .await;
}

fn let_go(_: Value) {}
