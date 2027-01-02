// SPDX-License-Identifier: AGPL-3.0-only
//! `psyche mail send` against a real socket, with the program killed in the middle.
#[expect(dead_code)]
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// An SMTP server that keeps what it took, and can leave the sender without an answer.
#[derive(Clone, Default)]
struct Post {
    came: Arc<Mutex<Vec<String>>>,
    silent: Arc<AtomicBool>,
}

impl Post {
    fn open(&self) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let post = self.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let post = post.clone();
                thread::spawn(move || post.serve(stream.unwrap()));
            }
        });
        port
    }

    fn serve(&self, mut stream: TcpStream) -> std::io::Result<()> {
        let mut lines = BufReader::new(stream.try_clone()?).lines();
        stream.write_all(b"220 test\r\n")?;
        while let Some(line) = lines.next().transpose()? {
            let answer = match line.split_whitespace().next().unwrap_or_default() {
                "EHLO" => "250 test",
                "QUIT" => "221 bye",
                "DATA" => {
                    stream.write_all(b"354 go on\r\n")?;
                    let mut mail = String::new();
                    while let Some(line) = lines.next().transpose()?.filter(|line| line != ".") {
                        mail += &format!("{line}\n");
                    }
                    self.came.lock().unwrap().push(mail);
                    if self.silent.load(Ordering::Relaxed) {
                        // Hold the line until the sender is gone.
                        return lines.next().transpose().map(drop);
                    }
                    "250 taken"
                }
                _ => "250 fine",
            };
            stream.write_all(format!("{answer}\r\n").as_bytes())?;
        }
        Ok(())
    }

    fn count(&self) -> usize {
        self.came.lock().unwrap().len()
    }
}

fn start(home: &Path, more: &[&str]) -> Child {
    let mut child = support::binary()
        .env("PSYCHE_HOME", home)
        .args(["mail", "send", "bo@x.example", "Trip"])
        .args(more)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"See you.").unwrap();
    child
}

fn send(home: &Path, more: &[&str]) -> Value {
    let out = start(home, more).wait_with_output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"))
}

#[test]
fn a_mail_whose_program_was_killed_is_looked_for_and_never_sent_twice_by_itself() {
    let home = tempfile::tempdir().unwrap();
    let home = home.path();
    let post = Post::default();
    let smtp = json!({"host":"127.0.0.1","port":post.open(),"security":"plain"});
    let mail = json!({"mail":{"from":"agent@desk.example","smtp":smtp}});
    fs::write(home.join("connections.json"), mail.to_string()).unwrap();

    post.silent.store(true, Ordering::Relaxed);
    let mut first = start(home, &["--id", "trip"]);
    let begun = Instant::now();
    while post.count() == 0 {
        assert!(
            begun.elapsed() < Duration::from_secs(20),
            "nothing was sent"
        );
        thread::sleep(Duration::from_millis(10));
    }
    // While that program lives, its mail is its own, also for an impatient person.
    for more in [&["--id", "trip"][..], &["--id", "trip", "--again"]] {
        assert_eq!(send(home, more)["state"], "open");
    }
    first.kill().unwrap();
    first.wait().unwrap();
    post.silent.store(false, Ordering::Relaxed);

    // Nobody can look here, so it stays unknown however often somebody asks.
    for _ in 0..2 {
        let said = send(home, &["--id", "trip"]);
        assert_eq!(said["state"], "unknown", "{said}");
        assert!(said["detail"].as_str().unwrap().contains("--again"));
    }
    assert_eq!(post.count(), 1);

    // The person looked, and the same mail goes out once more. Then it is over.
    for more in [
        &["--id", "trip", "--again"][..],
        &["--id", "trip", "--again"],
    ] {
        assert_eq!(send(home, more)["state"], "delivered");
        assert_eq!(post.count(), 2);
    }
    assert_eq!(send(home, &["--id", "trip"])["state"], "delivered");
    assert_eq!(post.count(), 2);
    let came = post.came.lock().unwrap();
    let id = |mail: &str| {
        let line = mail.lines().find(|line| line.starts_with("Message-ID"));
        line.unwrap().to_owned()
    };
    assert_eq!(id(&came[0]), id(&came[1]));
}

#[test]
fn a_mail_without_a_name_says_its_name_before_it_goes_out() {
    let home = tempfile::tempdir().unwrap();
    let post = Post::default();
    let smtp = json!({"host":"127.0.0.1","port":post.open(),"security":"plain"});
    let mail = json!({"mail":{"from":"agent@desk.example","smtp":smtp}});
    fs::write(home.path().join("connections.json"), mail.to_string()).unwrap();
    let out = start(home.path(), &[]).wait_with_output().unwrap();
    let said: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(said["state"], "delivered");
    let id = said["id"].as_str().unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains(&format!("--id {id}")));
    // To send one again takes its name.
    let out = start(home.path(), &["--again"]).wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(post.count(), 1);
}
