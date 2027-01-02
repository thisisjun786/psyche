// SPDX-License-Identifier: AGPL-3.0-only
//! Large files in the installed program: the history of Git keeps three lines,
//! and every way of reading gives the bytes. Most of it runs with the folders of
//! this computer and with an S3-compatible store.
#[path = "../../../../crates/storage/tests/common/s3.rs"]
#[expect(dead_code)]
mod s3;

use super::*;
use psys_storage::{
    http_client,
    large_files::{Address, Bucket, LargeFiles, Sha256},
};
use sha2::Digest as _;
use std::{os::unix::fs::MetadataExt, time::SystemTime};
use tokio::runtime::Runtime;
use tokio_postgres::NoTls;

const SIZE: usize = (8 << 20) + 1;
/// Git with the settings of a person who installed Git LFS.
const LFS: &str = "[filter \"lfs\"]\n\tclean = git-lfs clean -- %f\n\tsmudge = git-lfs smudge -- %f
\tprocess = git-lfs filter-process\n\trequired = true\n";

fn film(seed: u8) -> Vec<u8> {
    (0..SIZE).map(|at| (at / 11) as u8 ^ seed).collect()
}

fn named(bytes: &[u8]) -> Sha256 {
    Sha256(sha2::Sha256::digest(bytes).into())
}

fn pointer(bytes: &[u8]) -> String {
    format!(
        "large-file 1\nsha256 {}\nsize {}",
        named(bytes),
        bytes.len()
    )
}

/// The store of a computer, on its disk or elsewhere.
struct Store {
    runtime: Runtime,
    outside: Option<(String, s3::Objects)>,
}

impl Store {
    /// A computer with its files at home, and one with a bucket.
    fn both(name: &str) -> [(Computer, Self); 2] {
        [false, true].map(|outside| {
            let runtime = Runtime::new().unwrap();
            let kind = if outside { "s3" } else { "disk" };
            let mut here = Computer::new(&format!("{name}_{kind}"));
            let outside = outside.then(|| runtime.block_on(s3::serve()));
            if let Some((address, _)) = &outside {
                here.set("PSYCHE_LARGE_FILES", address);
                here.set("PSYCHE_LARGE_FILES_KEY_ID", "id");
                here.set("PSYCHE_LARGE_FILES_SECRET", "secret");
            }
            (here, Self { runtime, outside })
        })
    }

    fn files(&self, here: &Computer) -> LargeFiles {
        match &self.outside {
            Some((address, _)) => LargeFiles::new(
                Address::parse(address).unwrap(),
                "us-east-1",
                "id".into(),
                "secret".into(),
            ),
            None => LargeFiles::built_in(here.at("home")),
        }
    }

    fn names(&self, here: &Computer) -> Vec<String> {
        let listed = self.files(here);
        let listed = self.runtime.block_on(listed.list(Bucket::Files)).unwrap();
        listed.into_iter().map(|object| object.key).collect()
    }

    /// Lose an object, as no clean-up would.
    fn lose(&self, here: &Computer, sha256: &Sha256) {
        let name = sha256.to_string();
        match &self.outside {
            Some((_, objects)) => drop(objects.lock().unwrap().remove(&name).unwrap()),
            None => fs::remove_file(here.at("home/files").join(name)).unwrap(),
        }
    }
}

impl Computer {
    fn blob(&self, folder: &str, name: &str) -> String {
        self.plain(folder, &["cat-file", "blob", &format!("HEAD:{name}")])
    }

    /// What a file holds, by its hash, so that a failure prints no film.
    fn holds(&self, path: &str) -> Sha256 {
        named(&fs::read(self.at(path)).unwrap())
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_working_folder_shows_a_large_file_and_its_history_keeps_three_lines() {
    for (here, store) in Store::both("folder") {
        let first = film(0);
        here.git(&["create", "app"]);
        here.git(&["clone", "app", "work"]);
        // A person adds it as any file, and nothing names it before.
        here.commit("work", "film", &first);
        assert_eq!(here.blob("work", "film"), pointer(&first));
        assert_eq!(here.holds("work/film"), named(&first));
        // A file up to 8 MiB is one of Git.
        here.commit("work", "small", &first[1..]);
        let size = here.plain("work", &["cat-file", "-s", "HEAD:small"]);
        assert_eq!(size, (SIZE - 1).to_string());
        assert!(store.names(&here).is_empty());
        here.git(&["push", "work"]);
        assert_eq!(store.names(&here), [named(&first).to_string()]);
        let staged = || fs::read_dir(here.at("work/.git/large-files")).unwrap();
        assert_eq!(staged().count(), 0, "the store has it now");

        let second = film(1);
        here.commit("work", "film", &second);
        // Git looks at it again and finds nothing to do.
        fs::File::options()
            .write(true)
            .open(here.at("work/film"))
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(60))
            .unwrap();
        assert_eq!(here.plain("work", &["status", "--porcelain"]), "");
        // A new repository can start from a folder that has not pushed it yet.
        here.git(&["create", "other", "--from", "work"]);
        here.git(&["clone", "other", "copy"]);
        assert_eq!(here.holds("copy/film"), named(&second));
        assert_eq!(staged().count(), 1, "the folder still has it");
        // Git can end lines as on Windows, also those that stand for a file.
        here.commit("copy", ".gitattributes", "film text eol=crlf\n");
        let third = film(10);
        here.commit("copy", "film", &third);
        here.git(&["push", "copy"]);
        here.git(&["clone", "other", "windows"]);
        assert_eq!(here.holds("windows/film"), named(&third));
        here.plain("windows", &["checkout", "-q", "HEAD~1"]);
        assert_eq!(here.holds("windows/film"), named(&second));
        assert_eq!(here.plain("windows", &["status", "--porcelain"]), "");
        here.git(&["push", "work"]);
        // Old and new come back, here and in a new folder.
        here.plain("work", &["checkout", "-q", "HEAD~1"]);
        assert_eq!(here.holds("work/film"), named(&first));
        here.git(&["clone", "app", "again"]);
        assert_eq!(here.holds("again/film"), named(&second));
        assert_eq!(here.plain("again", &["status", "--porcelain"]), "");

        // A check gets the file, and a folder whose store is gone keeps the lines.
        here.plain("again", &["switch", "-qc", "more"]);
        here.commit("again", "note", "x");
        here.git(&["push", "again"]);
        here.git(&["pull", "open", "app", "more", "More"]);
        let size = format!("test $(wc -c < film) -eq {SIZE}");
        here.git(&["pull", "check", "app", "1", "size", "--", "sh", "-c", &size]);
        store.lose(&here, &named(&first));
        here.plain("again", &["checkout", "-q", "HEAD~2"]);
        assert_eq!(
            fs::read_to_string(here.at("again/film")).unwrap().trim(),
            pointer(&first)
        );
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn signed_addresses_take_and_give_large_files_whole_and_in_ranges() {
    for (here, store) in Store::both("signed") {
        let film = film(2);
        here.git(&["create", "app"]);
        let all = here.git(&["pass", "jo"]);
        let server = here.start(&["git", "serve", "--listen", "127.0.0.1:0"]);
        let batch = format!("http://{}/git/app.git/info/lfs/objects/batch", server.1);
        let http = http_client::new();
        let ask = async |operation: &str, pass: &str| {
            let object = json!({"oid":named(&film).to_string(),"size":SIZE});
            let asked = http
                .post(&batch)
                .basic_auth("git", Some(pass))
                .header("accept", "application/vnd.git-lfs+json")
                .header("content-type", "application/vnd.git-lfs+json")
                .body(
                    json!({"operation":operation,"transfers":["basic"],"objects":[object]})
                        .to_string(),
                );
            let answer = asked.send().await.unwrap();
            let status = answer.status().as_u16();
            let text = answer.text().await.unwrap();
            (
                status,
                serde_json::from_str::<Value>(&text).unwrap_or_default(),
            )
        };
        let send = async |action: &Value, bytes: &[u8]| {
            let mut request = http
                .put(action["href"].as_str().unwrap())
                .body(bytes.to_vec());
            for (name, value) in action["header"].as_object().into_iter().flatten() {
                request = request.header(name, value.as_str().unwrap());
            }
            request.send().await.unwrap().status().as_u16()
        };
        store.runtime.block_on(async {
            assert_eq!(ask("download", "wrong").await.0, 401);
            let (status, answer) = ask("download", &all).await;
            assert_eq!(
                (status, &answer["objects"][0]["error"]["code"]),
                (200, &json!(404))
            );
            let (_, answer) = ask("upload", &all).await;
            let upload = &answer["objects"][0]["actions"]["upload"];
            assert_eq!(upload["expires_in"], 3600, "{answer}");
            // The store takes these bytes and no others.
            assert!(send(upload, &film[1..]).await >= 400);
            assert!(send(upload, &film).await < 300);
        });

        // Any clone of Git can commit the lines that stand for it.
        let address = format!("http://git:{all}@{}/git/app.git", server.1);
        here.plain(".", &["clone", "-q", &address, "plain"]);
        here.commit("plain", "film", pointer(&film) + "\n");
        here.plain("plain", &["push", "-q", "origin", "HEAD:main"]);
        here.git(&["clone", "app", "work"]);
        assert_eq!(here.holds("work/film"), named(&film));

        store.runtime.block_on(async {
            let (_, answer) = ask("upload", &all).await;
            assert!(answer["objects"][0]["actions"].is_null(), "{answer}");
            let (_, answer) = ask("download", &all).await;
            let href = answer["objects"][0]["actions"]["download"]["href"].as_str();
            let href = href.unwrap();
            let read = async |href: &str, range: Option<&str>| {
                let mut asked = http.get(href);
                if let Some(range) = range {
                    asked = asked.header("range", range);
                }
                let answer = asked.send().await.unwrap();
                let status = answer.status().as_u16();
                let place = answer.headers().get("content-range").cloned();
                let place = place.map(|place| place.to_str().unwrap().to_owned());
                (status, place, named(&answer.bytes().await.unwrap()))
            };
            assert_eq!(read(href, None).await, (200, None, named(&film)));
            let (status, place, part) = read(href, Some("bytes=4194300-4194309")).await;
            let wanted = named(&film[4_194_300..4_194_310]);
            assert_eq!((status, part), (206, wanted));
            assert_eq!(place.unwrap(), format!("bytes 4194300-4194309/{SIZE}"));
            if store.outside.is_none() {
                // An address for one file opens no other.
                let other = href.replace(&named(&film).to_string(), &named(b"").to_string());
                assert_eq!(read(&other, None).await.0, 403);
            }
        });
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn the_standard_git_lfs_client_leaves_three_lines_and_gets_its_files_back() {
    if Command::new("git-lfs").arg("version").output().is_err() {
        assert!(std::env::var_os("CI").is_none(), "CI has to have git-lfs");
        eprintln!("git-lfs is not installed here; CI runs this test");
        return;
    }
    for (here, store) in Store::both("lfs") {
        let film = film(3);
        here.git(&["create", "app"]);
        let all = here.git(&["pass", "jo"]);
        let server = here.start(&["git", "serve", "--listen", "127.0.0.1:0"]);
        let address = format!("http://git:{all}@{}/git/app.git", server.1);
        let config = fs::read_to_string(here.at("gitconfig")).unwrap();
        fs::write(here.at("gitconfig"), config + LFS).unwrap();
        here.plain(".", &["clone", "-q", &address, "mine"]);
        here.plain("mine", &["lfs", "install", "--local"]);
        here.plain("mine", &["lfs", "track", "*.mov"]);
        here.commit("mine", "film.mov", &film);
        let text = here.blob("mine", "film.mov");
        assert_eq!(text.lines().count(), 3, "{text}");
        assert!(text.contains(&format!("oid sha256:{}", named(&film))));
        here.plain("mine", &["push", "-q", "origin", "HEAD:main"]);
        assert_eq!(store.names(&here), [named(&film).to_string()]);

        here.plain(".", &["clone", "-q", &address, "theirs"]);
        assert_eq!(here.holds("theirs/film.mov"), named(&film));
        // So does a folder of this computer, which can send one as well.
        here.git(&["clone", "app", "work"]);
        assert_eq!(here.holds("work/film.mov"), named(&film));
        assert_eq!(here.plain("work", &["status", "--porcelain"]), "");
        let other = self::film(4);
        here.commit("work", "other.mov", &other);
        assert!(here.blob("work", "other.mov").contains("oid sha256:"));
        here.git(&["push", "work"]);
        here.plain("theirs", &["pull", "-q"]);
        assert_eq!(here.holds("theirs/other.mov"), named(&other));

        // Older and newer versions come as they are asked for, with no server.
        here.git(&["clone", "app", "versions"]);
        let newer = self::film(9);
        here.commit("work", "film.mov", &newer);
        here.git(&["push", "work"]);
        here.git(&["clone", "app", "versions"]);
        here.plain("versions", &["merge", "-q", "--ff-only", "origin/main"]);
        assert_eq!(here.holds("versions/film.mov"), named(&newer));
        here.git(&["clone", "app", "latest"]);
        here.plain("latest", &["checkout", "-q", "HEAD~1"]);
        assert_eq!(here.holds("latest/film.mov"), named(&film));
        assert_eq!(here.plain("latest", &["status", "--porcelain"]), "");

        // A job elsewhere gets them with its pass.
        let (_hub, _worker) = fleet(&here);
        let to = here.at("job");
        let clone = "git clone -q \"$PSYCHE_GIT_URL\" \"$1\"";
        let program = ["sh", "-c", clone, "sh", to.to_str().unwrap()];
        let assign = ["fleet", "assign", "--id", "see", "--repo", "app", "--"];
        here.psyche(&[&assign[..], &program].concat());
        let job = ended(&here, "see");
        assert_eq!(job["state"], "succeeded", "{job}");
        assert_eq!(here.holds("job/other.mov"), named(&other));

        // Git LFS can keep its files elsewhere, and a person can be without it.
        let config = fs::read_to_string(here.at("gitconfig")).unwrap();
        let moved = format!("{config}[lfs]\n\tstorage = {}\n", here.at("lfs").display());
        fs::write(here.at("gitconfig"), moved).unwrap();
        here.git(&["clone", "app", "moved"]);
        assert_eq!(here.holds("moved/other.mov"), named(&other));
        fs::write(here.at("gitconfig"), config.replace(LFS, "")).unwrap();
        here.git(&["clone", "app", "without"]);
        assert_eq!(here.plain("without", &["status", "--porcelain"]), "");
        assert!(fs::metadata(here.at("without/other.mov")).unwrap().len() < 200);

        // A file that Git LFS would take can have our own lines, such as from the
        // agent. A clone has the file and stages nothing.
        fs::write(here.at("gitconfig"), &config).unwrap();
        fs::write(here.at("lines"), pointer(&newer) + "\n").unwrap();
        let lines = here.at("lines");
        let hash = ["hash-object", "-w", "--no-filters", lines.to_str().unwrap()];
        let entry = format!("100644,{},own.mov", here.plain("work", &hash));
        here.plain("work", &["update-index", "--add", "--cacheinfo", &entry]);
        here.plain("work", &["commit", "-qm", "Own"]);
        here.git(&["push", "work"]);
        here.git(&["clone", "app", "exact"]);
        assert_eq!(here.holds("exact/own.mov"), named(&newer));
        assert_eq!(here.holds("exact/film.mov"), named(&newer));
        here.plain("exact", &["diff", "--cached", "--quiet"]);
    }
}

/// A conversation in a folder that somebody chose uses the files of the same home.
#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_file_in_git_and_in_any_session_folder_stands_in_one_place() {
    let here = Computer::new("one_place");
    let mut plan = film(8);
    // A picture costs few tokens, so nothing is summarized here.
    plan[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    here.git(&["create", "app"]);
    here.git(&["clone", "app", "work"]);
    here.commit("work", "plan.png", &plan);
    here.git(&["push", "work"]);
    let done = json!({"type":"response.completed","response":{"output":[
        {"type":"message","role":"assistant","content":[{"type":"output_text","text":"DONE"}]}
    ]}});
    let gateway = Gateway::new(vec![format!("data: {done}\n\n"); 8]);
    let run = |sessions: &str, rest: &[&str]| {
        let args = ["run", "--model", "gpt-6.2-sol", "--session", "case"];
        let mut command = here.command(&args);
        command
            .env("PSYCHE_ENGINES", "moirai")
            .env("PSYCHE_FORMAT", "openai-responses")
            .env("ICARUS_BASE_URL", gateway.base_url())
            .env("ICARUS_API_KEY", "local")
            .args(["--sessions", here.at(sessions).to_str().unwrap()])
            .args(rest);
        success(command.output().unwrap(), rest);
    };
    let kept = |folder: &str| match fs::read_dir(here.at(folder).join("files")) {
        Ok(files) => files.count(),
        Err(_) => 0,
    };
    let reads = || {
        let requests = gateway.requests();
        let chat = requests.iter().rfind(|request| request["input"].is_array());
        chat.unwrap()["input"]
            .to_string()
            .contains("data:image/png;base64,")
    };
    for sessions in ["talks", "other/sessions"] {
        run(sessions, &["--file", "work/plan.png", "Read it."]);
        assert!(reads(), "{sessions}");
    }
    assert_eq!((kept("home"), kept("talks"), kept("other")), (1, 0, 0));

    // An earlier version kept it beside the conversations.
    let name = named(&plan).to_string();
    fs::create_dir_all(here.at("talks/files")).unwrap();
    let (now, before) = (here.at("home/files"), here.at("talks/files"));
    fs::rename(now.join(&name), before.join(&name)).unwrap();
    run("talks", &["And now?"]);
    assert!(reads(), "the file came along");
    assert_eq!((kept("home"), kept("talks")), (1, 0));
    here.git(&["clone", "app", "again"]);
    assert_eq!(here.holds("again/plan.png"), named(&plan));
}

/// A hub and another computer that works for it.
fn fleet(here: &Computer) -> (Running, Running) {
    let hub = here.start(&["fleet", "serve", "--no-local", "--listen", "127.0.0.1:0"]);
    let invited = here.psyche(&["fleet", "invite", "--name", "far"]);
    let far = |args: &[&str]| {
        let mut command = here.command(args);
        command.env("PSYCHE_HOME", here.at("far"));
        // It has nothing of the hub.
        for (name, _) in &here.settings {
            command.env_remove(name);
        }
        command
    };
    let mut join = far(&["worker", "join", &format!("https://{}", hub.1)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let token = invited.lines().last().unwrap();
    writeln!(join.stdin.take().unwrap(), "{token}").unwrap();
    assert!(join.wait().unwrap().success());
    let worker = Running::start(&mut far(&["worker", "run"]));
    (hub, worker)
}

fn ended(here: &Computer, id: &str) -> Value {
    let start = Instant::now();
    loop {
        let job: Value = serde_json::from_str(&here.psyche(&["fleet", "job", id])).unwrap();
        if ["succeeded", "failed"].contains(&job["state"].as_str().unwrap()) {
            return job;
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{job}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_job_elsewhere_clones_and_pushes_large_files_with_plain_git() {
    for (here, store) in Store::both("job") {
        let (first, second) = (film(5), film(6));
        here.git(&["create", "app"]);
        here.git(&["clone", "app", "work"]);
        here.commit("work", "film", &first);
        here.git(&["push", "work"]);
        fs::write(here.at("second"), &second).unwrap();
        let (_hub, _worker) = fleet(&here);
        // Another repository in the job is none of the hub's business.
        let script = "set -e; git clone -q \"$PSYCHE_GIT_URL\" \"$1/copy\"; cd \"$1/copy\"
            cmp film \"$1/work/film\"; cp \"$1/second\" second; git add second
            git commit -qm Second; git push -q origin \"HEAD:$PSYCHE_GIT_BRANCH\"
            git init -q \"$1/own\"; cd \"$1/own\"; cp \"$1/second\" second; git add second
            test $(git cat-file -s :second) -gt 8388608";
        let folder = here.at("");
        let program = ["sh", "-c", script, "sh", folder.to_str().unwrap()];
        let assign = ["fleet", "assign", "--id", "cut", "--repo", "app", "--"];
        here.psyche(&[&assign[..], &program].concat());
        let job = ended(&here, "cut");
        assert_eq!(job["state"], "succeeded", "{job}");
        assert_eq!(here.blob("copy", "second"), pointer(&second));
        assert_eq!(store.names(&here).len(), 2);
        here.git(&["clone", "app", "result", "--branch", "job/cut"]);
        assert_eq!(here.holds("result/second"), named(&second));
    }
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_worker_fetches_the_file_of_a_job_once_and_keeps_it_for_the_next() {
    for (here, store) in Store::both("input") {
        let film = film(7);
        fs::write(here.at("film"), &film).unwrap();
        let (_hub, _worker) = fleet(&here);
        let assign = |id: &str| {
            let command = [
                "fleet",
                "assign",
                "--id",
                id,
                "--file",
                "film",
                "--",
                "sh",
                "-c",
                "sha256sum < \"$PSYCHE_INPUTS/film\" && ! echo x >> \"$PSYCHE_INPUTS/film\"",
            ];
            here.command(&command).output().unwrap()
        };
        assert!(assign("one").status.success());
        let job = ended(&here, "one");
        assert_eq!(job["state"], "succeeded", "{job}");
        assert!(job.to_string().contains(&named(&film).to_string()), "{job}");
        // The same order again is the same job, and another one under its name is refused.
        assert!(assign("one").status.success());
        let other = [
            "fleet",
            "assign",
            "--id",
            "one",
            "--file",
            "gitconfig",
            "--",
            "true",
        ];
        assert!(!here.command(&other).output().unwrap().status.success());

        let cached = here
            .at("far/fleet/inputs/worker")
            .join(named(&film).to_string());
        let before = fs::metadata(&cached).unwrap();
        assert!(assign("two").status.success());
        assert_eq!(ended(&here, "two")["state"], "succeeded");
        let after = fs::metadata(&cached).unwrap();
        assert_eq!(before.ino(), after.ino());

        // The files stay while one job names them.
        let held = || {
            let held = "SELECT count(*) FROM psyche_files.objects
                WHERE kind='run' AND released IS NULL";
            count(&here, &store, held)
        };
        assert_eq!(held(), 2);
        for id in ["one", "two"] {
            here.psyche(&["fleet", "forget", id]);
        }
        assert_eq!(held(), 0);
        // A file that is nowhere fails the job with a reason.
        for name in ["missing", "home"] {
            let command = ["fleet", "assign", "--file", name, "--", "true"];
            let out = here.command(&command).output().unwrap();
            assert_eq!(out.status.code(), Some(2), "{name}");
        }
    }
}

fn config(here: &Computer) -> tokio_postgres::Config {
    let mut settings = here.settings.iter();
    let address = settings.rfind(|(name, _)| name == "PSYCHE_SEAT_POSTGRES");
    address.unwrap().1.parse().unwrap()
}

fn count(here: &Computer, store: &Store, sql: &str) -> i64 {
    store.runtime.block_on(async {
        let (db, driver) = config(here).connect(NoTls).await.unwrap();
        tokio::spawn(driver);
        db.query_one(sql, &[]).await.unwrap().get(0)
    })
}

#[test]
#[ignore = "requires a disposable local PostgreSQL with database creation rights and Git"]
fn a_backup_brings_the_large_files_of_git_and_of_jobs_back() {
    for (mut here, store) in Store::both("kept") {
        let (film, given) = (film(8), b"for a job".to_vec());
        here.psyche(&["migrate"]);
        for folder in ["sets", "state", "ledger"] {
            fs::create_dir(here.at(folder)).unwrap();
        }
        let settings = |here: &Computer, data: &str| {
            let settings = json!({"backups":here.at("sets"),"state":here.at("state"),
                "ledger":here.at("ledger"),"data":here.at(data),"interval_seconds":3600,"keep":2});
            fs::write(here.at("recovery.json"), settings.to_string()).unwrap();
        };
        settings(&here, "data");
        let file = here.at("recovery.json").to_str().unwrap().to_owned();
        here.set("PSYCHE_RECOVERY", file);
        here.psyche(&["backup", "init"]);
        here.git(&["create", "app"]);
        here.git(&["clone", "app", "work"]);
        here.commit("work", "film", &film);
        here.git(&["push", "work"]);
        fs::write(here.at("given"), &given).unwrap();
        here.psyche(&["fleet", "assign", "--file", "given", "--", "true"]);
        let set = here.psyche(&["backup", "run"]);

        let target = here.database(if store.outside.is_some() {
            "s3_to"
        } else {
            "disk_to"
        });
        here.set("PSYCHE_TARGET_POSTGRES", target.clone());
        // Everything of before is lost.
        match &store.outside {
            Some((_, objects)) => objects.lock().unwrap().clear(),
            None => fs::remove_dir_all(here.at("data/files")).unwrap(),
        }
        here.psyche(&["restore", &set, here.at("restored").to_str().unwrap()]);
        here.set("PSYCHE_SEAT_POSTGRES", target);
        settings(&here, "restored");
        // The set comes back to a folder, from where the owner fills a bucket again.
        here.settings
            .retain(|(name, _)| !name.starts_with("PSYCHE_LARGE_FILES"));
        here.git(&["clone", "app", "back"]);
        assert_eq!(here.holds("back/film"), named(&film));
        let files = LargeFiles::built_in(here.at("restored"));
        let (sha256, size) = (named(&given), given.len() as u64);
        let found = files.holds(Bucket::Files, &sha256, size);
        assert!(store.runtime.block_on(found).unwrap());
        let held = "SELECT count(*) FROM psyche_files.objects WHERE released IS NULL";
        assert_eq!(count(&here, &store, held), 2);
    }
}
