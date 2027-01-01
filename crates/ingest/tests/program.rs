// SPDX-License-Identifier: AGPL-3.0-only
use psys_connector_runner::{Connector, Error as Failed, Failure};
use psys_ingest::{Account, Ask, Error, Event, MessageId, Program, Read, Reader};

fn program(work: &std::path::Path, script: &str) -> Program {
    let account = Account {
        connector: "post".into(),
        id: "ann".into(),
    };
    let connector = Connector::new("/bin/sh").unwrap().args(["-c", script]);
    Program::new(account, connector, work)
}

async fn read(script: &str) -> Result<Read, Error> {
    let work = tempfile::tempdir().unwrap();
    let ask = Ask {
        cursor: Some("17".into()),
        excluded: vec!["spam".into()],
    };
    program(work.path(), script).read(&ask).await
}

#[tokio::test]
async fn a_program_gets_the_cursor_and_returns_events_and_files() {
    let work = tempfile::tempdir().unwrap();
    let script = r#"read -r line
        printf '%s' "$line" > 1.bin
        echo '{"v":1,"item":{"kind":"room","room":"inbox","name":"Inbox"}}'
        echo '{"v":1,"item":{"kind":"message","room":"inbox","id":"a","sent_ms":5,"sender":{"id":"bo"},"text":"hi","files":[{"name":"plan.pdf","media_type":"application/pdf","path":"1.bin"}]}}'
        echo '{"v":1,"item":{"kind":"deleted","room":"inbox","id":"b"}}'
        echo '{"v":1,"item":{"kind":"covered","room":"inbox","from_ms":0,"to_ms":9}}'
        echo '{"v":1,"done":{"cursor":"18","more":true}}'"#;
    let program = program(work.path(), script);
    let ask = Ask {
        cursor: Some("17".into()),
        excluded: vec!["spam".into()],
    };
    let read = program.read(&ask).await.unwrap();
    assert_eq!((read.cursor.as_deref(), read.more), (Some("18"), true));
    assert_eq!(read.events.len(), 4);
    let Event::Message(message) = &read.events[1] else {
        panic!("{:?}", read.events);
    };
    assert_eq!((&*message.text, message.revised_ms), ("hi", None));
    let request = std::fs::read(message.files[0].path.as_ref().unwrap()).unwrap();
    let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
    let input = serde_json::json!({"account": "ann", "cursor": "17", "excluded": ["spam"]});
    assert_eq!(request["input"], input);
    // The files go once the store has them.
    drop(read);
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_round_that_is_not_understood_or_fails_returns_nothing() {
    for script in [
        r#"echo '{"v":1,"item":{"kind":"send","room":"a","text":"hi"}}'; echo '{"v":1,"done":{}}'"#,
        r#"echo '{"v":1,"done":7}'"#,
        r#"echo '{"v":1,"item":{"kind":"message","room":"a","id":"a","sent_ms":5,"sender":{"id":"bo"},"text":"","files":[{"name":"a","media_type":"b","path":"../a"}]}}'; echo '{"v":1,"done":{}}'"#,
    ] {
        let error = read(script).await.unwrap_err();
        assert_eq!(error, Error::Connector(Failed::Protocol), "{script}");
    }
    let signed_out = read(r#"echo '{"v":1,"error":"sign_in"}'"#).await;
    assert_eq!(
        signed_out.unwrap_err(),
        Error::Connector(Failed::Reported(Failure::SignIn))
    );
}

#[test]
fn an_address_names_one_message() {
    assert_eq!(MessageId(12).to_string(), "ingest:12");
    assert_eq!("ingest:12".parse(), Ok(MessageId(12)));
    for text in ["12", "record:12", "ingest:", "ingest:x"] {
        assert!(text.parse::<MessageId>().is_err(), "{text}");
    }
}
