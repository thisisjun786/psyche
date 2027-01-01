// SPDX-License-Identifier: AGPL-3.0-only
use psys_ingest::{Account, Ask, Event, Maildir, Message, Read, Reader};
use std::{fs, path::Path, time::Duration};

fn put(folder: &Path, name: &str, mail: &str) {
    for part in ["cur", "new", "tmp"] {
        fs::create_dir_all(folder.join(part)).unwrap();
    }
    fs::write(folder.join("new").join(name), mail).unwrap();
}

/// A file counts once its moment has passed.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(1_100)).await;
}

fn reader(folder: &Path) -> Maildir {
    let account = Account {
        connector: "maildir".into(),
        id: "ann@harbor.example".into(),
    };
    Maildir::new(account, folder)
}

fn ask(cursor: Option<String>, excluded: &[&str]) -> Ask {
    let excluded = excluded.iter().map(|room| (*room).into()).collect();
    Ask { cursor, excluded }
}

fn messages(read: &Read) -> Vec<&Message> {
    let messages = read.events.iter().filter_map(|event| match event {
        Event::Message(message) => Some(message),
        _ => None,
    });
    messages.collect()
}

const PLAN: &str = "From: Bo Lee <bo@x.example>\r\nMessage-ID: <1@x>\r\nIn-Reply-To: <0@x>\r\nDate: Fri, 1 Jan 2027 09:00:00 +0000\r\nSubject: =?utf-8?B?7KCQ7Ius?=\r\nMIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nLunch at noon =E2=98=95\r\n--b\r\nContent-Type: application/pdf\r\nContent-Disposition: attachment; filename=plan.pdf\r\nContent-Transfer-Encoding: base64\r\n\r\ncGxhbg==\r\n--b--\r\n";

#[tokio::test]
async fn mail_is_read_with_its_words_and_files_and_the_folder_stays_as_it_is() {
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), "1.a", PLAN);
    put(
        &dir.path().join(".Work"),
        "2.b",
        "Subject: no date\n\nHello",
    );
    settle().await;
    let reader = reader(dir.path());
    let first = reader.read(&ask(None, &[])).await.unwrap();
    let found = messages(&first);
    assert_eq!(found.len(), 2);
    let plan = found.iter().find(|one| one.room == "INBOX").unwrap();
    assert_eq!((&*plan.id, plan.sent_ms), ("1@x", 1_798_794_000_000));
    assert_eq!(plan.text.trim(), "Subject: 점심\n\nLunch at noon \u{2615}");
    assert_eq!(
        (&*plan.sender.id, plan.sender.name.as_deref()),
        ("bo@x.example", Some("Bo Lee"))
    );
    assert_eq!(plan.reply_to.as_deref(), Some("0@x"));
    assert_eq!(
        (&*plan.files[0].name, &*plan.files[0].media_type),
        ("plan.pdf", "application/pdf")
    );
    assert_eq!(
        fs::read(plan.files[0].path.as_ref().unwrap()).unwrap(),
        b"plan"
    );
    assert_eq!(plan.raw.as_deref(), Some(PLAN));
    let other = found.iter().find(|one| one.room == "Work").unwrap();
    assert_eq!(other.id, "2.b");
    assert!(dir.path().join("new/1.a").exists());

    // Only what came since. A new flag shows the same message again under the same ID.
    let cursor = first.cursor.clone();
    let again = reader.read(&ask(cursor.clone(), &[])).await.unwrap();
    assert_eq!((again.events.len(), &again.cursor), (0, &cursor));
    fs::rename(dir.path().join("new/1.a"), dir.path().join("cur/1.a:2,S")).unwrap();
    settle().await;
    let flagged = reader.read(&ask(cursor, &[])).await.unwrap();
    assert_eq!(messages(&flagged)[0].id, "1@x");
}

#[tokio::test]
async fn a_large_folder_comes_in_rounds_and_a_room_that_is_left_out_is_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    for number in 0..120 {
        put(
            dir.path(),
            &format!("{number}.a"),
            &format!("Message-ID: <{number}@x>\n\nhi"),
        );
    }
    put(&dir.path().join("Spam"), "1.s", "\n\nBuy this");
    settle().await;
    let reader = reader(dir.path());
    let (mut cursor, mut ids, mut rounds) = (None, vec![], 0);
    loop {
        let read = reader.read(&ask(cursor, &["Spam"])).await.unwrap();
        ids.extend(messages(&read).iter().map(|one| one.id.clone()));
        rounds += 1;
        cursor = read.cursor.clone();
        if !read.more {
            break;
        }
    }
    ids.sort();
    ids.dedup();
    assert_eq!((ids.len(), rounds), (120, 3));
    // A folder that is missing is no empty mailbox.
    assert!(
        self::reader(&dir.path().join("gone"))
            .read(&ask(None, &[]))
            .await
            .is_err()
    );
    assert!(reader.read(&ask(Some("x".into()), &[])).await.is_err());
}
