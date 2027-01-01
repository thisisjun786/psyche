// SPDX-License-Identifier: AGPL-3.0-only
//! Workers that use the hub's API key against a scripted provider.
mod support;

use psys_model::capability::{Registration, Registry};
use psys_model::relay::{
    ATTEMPTS, ErrorData, HubConnection, ROUTES, Record, Refusal, Refused, State,
};
use psys_model_relay::{Certificate, Door, Grants, Limits, Relay};
use psys_outlets::{
    Cancel,
    capability::{Capability, Verdict},
    model::{Model, ModelError, Piece, Stop},
};
use std::{path::Path, sync::Arc, time::Duration};
use support::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional},
    net::{TcpListener, TcpStream},
    sync::Notify,
};

fn records(state: &Path) -> Vec<Record> {
    #[derive(serde::Deserialize)]
    struct Line {
        record: Record,
    }
    let text = std::fs::read_to_string(state.join("attempts.jsonl")).unwrap();
    let lines = text.lines().filter(|line| !line.is_empty());
    lines
        .map(|line| serde_json::from_str::<Line>(line).unwrap().record)
        .collect()
}

fn last(state: &Path) -> Record {
    records(state).pop().unwrap()
}

/// Everything the hub keeps on disk.
fn stored(folder: &Path) -> String {
    let mut text = String::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        text += path.to_str().unwrap();
        if path.is_dir() {
            text += &stored(&path);
        } else {
            text += &std::fs::read_to_string(&path).unwrap();
        }
    }
    text
}

#[tokio::test]
async fn a_worker_without_any_key_gets_the_whole_answer_and_its_receipt() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![answer(12, 5)]).await;
    let routes = vec![provider.route("research")];
    let hub = Hub::start(home.path(), routes, Limits::default()).await;
    let worker = hub.worker(grant("build", &["research"])).await;
    let shown = serde_json::to_string(&worker.route).unwrap();
    assert!(
        !shown.contains(KEY) && !shown.contains(&provider.url),
        "{shown}"
    );

    let (pieces, end) = worker.ask().await;
    assert_eq!(end, Ok(Stop::Done));
    assert!(pieces.contains(&Piece::Text("Hello".into())), "{pieces:?}");
    {
        let seen = worker.seen.lock().unwrap();
        let [measured] = seen.as_slice() else {
            panic!("expected one measurement");
        };
        assert_eq!(measured.usage.account.as_deref(), Some("research"));
        assert_eq!(
            (measured.usage.input, measured.usage.output),
            (Some(10), Some(5))
        );
        assert_eq!(measured.cost_usd.as_deref(), Some("0.25"));
    }
    let record = last(home.path());
    assert_eq!(record.state, State::Completed);
    assert_eq!(
        (record.worker.as_str(), record.charged_tokens),
        ("build", 17)
    );
    assert_eq!(record.prompt_tokens, Some(12));
    let kept = stored(home.path());
    for secret in [KEY, PROMPT, "Hello", &worker.connection.token] {
        assert!(!kept.contains(secret), "{secret}");
    }
    hub.stop().await;
}

#[tokio::test]
async fn a_worker_that_disconnects_stops_the_provider_before_and_during_thinking() {
    for reply in [Reply::Silent, thinking()] {
        let home = tempfile::tempdir().unwrap();
        let provider = Provider::start(vec![reply]).await;
        let hub = Hub::start(
            home.path(),
            vec![provider.route("research")],
            Limits::default(),
        );
        let hub = hub.await;
        let worker = hub.worker(grant("build", &["research"])).await;
        let asking = tokio::spawn(async move {
            let _ = worker.ask().await;
        });
        eventually("the request arrives", || provider.asked() == 1).await;
        assert_eq!(provider.closed(), 0);
        // As if the worker's process ended.
        asking.abort();
        eventually("the provider is released", || provider.closed() == 1).await;
        eventually("the receipt", || last(home.path()).state != State::Running).await;
        let entries = records(home.path());
        let [started, ended] = entries.as_slice() else {
            panic!("expected a start and an end");
        };
        assert_eq!(ended.state, State::Interrupted);
        // Without a cap nothing was reserved, and an unknown use stays unknown.
        assert_eq!((started.charged_tokens, ended.charged_tokens), (0, 0));
        assert_eq!(ended.usage.output, None);
        assert_eq!(provider.asked(), 1);
        hub.stop().await;
    }
}

#[tokio::test]
async fn cancelling_on_the_worker_and_deleting_on_the_hub_both_stop_the_provider() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![Reply::Silent, thinking()]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let worker = hub.worker(grant("build", &["research"])).await;
    let cancel = Cancel::default();
    let stop = async {
        eventually("the request arrives", || provider.asked() == 1).await;
        cancel.cancel();
    };
    let ((_, end), ()) = tokio::join!(worker.ask_until(&cancel), stop);
    assert_eq!(end, Err(ModelError::Cancelled));
    eventually("the provider is released", || provider.closed() == 1).await;

    let response = worker
        .post(&worker.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    eventually("the second request", || provider.asked() == 2).await;
    let record = worker.connection.stop("attempt-1").await.unwrap().unwrap();
    assert_eq!(record.state, State::Interrupted);
    eventually("the provider is released", || provider.closed() == 2).await;
    // The open stream still ends with the same receipt.
    let text = response.text().await.unwrap();
    assert!(text.contains("\"receipt\""), "{text}");
    hub.stop().await;
}

#[tokio::test]
async fn the_hub_never_repeats_a_failed_request() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![status(503), answer(1, 1)]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let worker = hub.worker(grant("build", &["research"])).await;
    let (pieces, end) = worker.ask().await;
    assert!(matches!(end, Err(ModelError::Later { .. })), "{end:?}");
    let Some(Piece::Usage(usage)) = pieces.last() else {
        panic!("expected the HTTP status: {pieces:?}");
    };
    assert_eq!(usage.failure.unwrap().status, 503);
    assert_eq!(provider.asked(), 1);
    assert_eq!(last(home.path()).state, State::Failed);
    // Asking again is the worker's choice.
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    assert_eq!(provider.asked(), 2);
    hub.stop().await;
}

#[tokio::test]
async fn a_repeated_attempt_gets_the_first_ones_record_and_is_not_sent() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![answer(12, 5), Reply::Silent]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let worker = hub.worker(grant("build", &["research"])).await;
    let whole = worker
        .post(&worker.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(whole.status(), 200);
    whole.text().await.unwrap();
    let running = worker
        .post(&worker.attempt("attempt-2"))
        .send()
        .await
        .unwrap();
    eventually("the second request", || provider.asked() == 2).await;
    for (id, state) in [
        ("attempt-1", State::Completed),
        ("attempt-2", State::Running),
    ] {
        let again = worker.post(&worker.attempt(id)).send().await.unwrap();
        assert_eq!(again.status(), 409);
        let refused: Refused = serde_json::from_slice(&again.bytes().await.unwrap()).unwrap();
        assert_eq!(refused.error, Refusal::Duplicate);
        assert_eq!(refused.record.unwrap().state, state);
    }
    assert_eq!(provider.asked(), 2);
    drop(running);
    hub.stop().await;

    // A restarted hub still knows both.
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let connection = hub.connection(&worker.connection.token);
    let again = Worker::connect(connection, "talk").await;
    let refused = again
        .post(&again.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 409);
    assert_eq!(again.record("attempt-2").await.state, State::Interrupted);
    hub.stop().await;
}

#[tokio::test]
async fn a_token_opens_only_what_it_names_and_no_browser_gets_in() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![answer(1, 1)]).await;
    let routes = vec![provider.route("research"), provider.route("other")];
    let hub = Hub::start(home.path(), routes, Limits::default()).await;
    let worker = hub.worker(grant("build", &["research"])).await;
    let refusal = |response: reqwest::Response| async {
        let status = response.status().as_u16();
        let refused: Refused = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
        assert_eq!(status, refused.error.status());
        refused.error
    };
    let mut attempt = worker.attempt("attempt-1");
    attempt.route = "other".into();
    let sent = worker.post(&attempt).send().await.unwrap();
    assert_eq!(refusal(sent).await, Refusal::RouteNotAllowed);

    let mut attempt = worker.attempt("attempt-1");
    attempt.bytes = attempt.bytes.replace("\"fixture\"", "\"larger\"");
    let sent = worker.post(&attempt).send().await.unwrap();
    assert_eq!(refusal(sent).await, Refusal::ModelNotAllowed);
    // The two forms of a request must ask for the same thing.
    let mut attempt = worker.attempt("attempt-1");
    attempt.plain = Some(attempt.bytes.replace("\"fixture\"", "\"larger\""));
    let sent = worker.post(&attempt).send().await.unwrap();
    assert_eq!(refusal(sent).await, Refusal::Invalid);

    let page = worker
        .post(&worker.attempt("attempt-1"))
        .header("origin", "http://127.0.0.1");
    assert_eq!(refusal(page.send().await.unwrap()).await, Refusal::Origin);

    // Another worker learns nothing about this one's attempts.
    worker
        .post(&worker.attempt("attempt-1"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let other = hub.worker(grant("gpu", &["research"])).await;
    assert!(
        other
            .connection
            .record("attempt-1")
            .await
            .unwrap()
            .is_none()
    );
    assert!(other.connection.stop("attempt-1").await.unwrap().is_none());
    assert_eq!(provider.asked(), 1);

    // No request can make a token.
    for path in ["/", "/riya/v1/tokens", "/riya/v1/attempts/"] {
        let url = format!("{}{path}", hub.url);
        let sent = http()
            .post(url)
            .bearer_auth(&worker.connection.token)
            .send();
        assert_eq!(
            refusal(sent.await.unwrap()).await,
            Refusal::NotFound,
            "{path}"
        );
    }
    hub.stop().await;
}

#[tokio::test]
async fn an_expired_or_revoked_token_is_refused_while_other_workers_go_on() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![Reply::Silent, thinking(), answer(1, 1)]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let mut short = grant("short", &["research"]);
    short.expires_at_ms = now() + 200;
    let short = hub.issue(short);
    tokio::time::sleep(Duration::from_millis(220)).await;
    for token in [short.token.as_str(), "psyhub_guess", ""] {
        for path in [ROUTES.to_owned(), format!("{ATTEMPTS}/attempt-1")] {
            let sent = http()
                .get(format!("{}{path}", hub.url))
                .bearer_auth(token)
                .send();
            assert_eq!(sent.await.unwrap().status(), 401);
        }
    }

    let other = hub.worker(grant("gpu", &["research"])).await;
    for (asked, from_elsewhere) in [(1, false), (2, true)] {
        let issued = hub.issue(grant("build", &["research"]));
        let worker = Worker::connect(hub.connection(&issued.token), "talk").await;
        let revoke = async {
            eventually("the request arrives", || provider.asked() == asked).await;
            if from_elsewhere {
                let grants = Grants::open(home.path()).unwrap();
                grants.revoke(issued.id.short()).unwrap();
            } else {
                hub.relay.revoke(issued.id.short()).unwrap();
            }
            eventually("the provider is released", || provider.closed() == asked).await;
        };
        let ((_, end), ()) = tokio::join!(worker.ask(), revoke);
        assert!(end.is_err());
        let refused = worker.ask().await.1;
        let Err(error @ ModelError::Fatal(_)) = refused else {
            panic!("{refused:?}");
        };
        assert!(
            worker
                .gateway
                .diagnostic(&error)
                .unwrap()
                .text
                .contains("revoked")
        );
    }
    assert_eq!(other.ask().await.1, Ok(Stop::Done));
    hub.stop().await;
}

#[tokio::test]
async fn concurrent_requests_cannot_reserve_more_than_a_cap_that_the_owner_set() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![Reply::Silent, answer(12, 5), answer(12, 5)]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let probe = hub.worker(grant("probe", &["research"])).await;
    let one = u64::try_from(probe.attempt("attempt-0").bytes.len().div_ceil(2)).unwrap() + 100;

    // Room for one reservation and one settled answer, not for two at once.
    let mut limited = grant("build", &["research"]);
    limited.max_tokens = Some(one * 2 - 1);
    let worker = hub.worker(limited).await;
    let first = worker
        .post(&worker.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    eventually("the first request", || provider.asked() == 1).await;
    let (_, second) = worker.ask().await;
    let Err(error) = second else {
        panic!("the budget was exceeded");
    };
    assert!(
        worker
            .gateway
            .diagnostic(&error)
            .unwrap()
            .text
            .contains("budget")
    );
    assert_eq!(worker.seen.lock().unwrap()[0].usage.input, Some(0));
    // It was lost, so its use is unknown and stays reserved.
    drop(first);
    eventually("the end", || last(home.path()).state == State::Interrupted).await;
    assert!(worker.ask().await.1.is_err());
    assert_eq!(provider.asked(), 1);

    // A settled answer gives back what it did not use.
    let mut limited = grant("gpu", &["research"]);
    limited.max_tokens = Some(one + 17);
    let worker = hub.worker(limited).await;
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    assert!(worker.ask().await.1.is_err());
    assert_eq!(provider.asked(), 3);
    hub.stop().await;
}

#[tokio::test]
async fn a_grant_without_a_cap_serves_past_a_million_tokens_and_keeps_every_receipt() {
    let home = tempfile::tempdir().unwrap();
    let large = || answer(900_000, 5);
    let replies = vec![large(), Reply::Silent, large(), large()];
    let provider = Provider::start(replies).await;
    let routes = vec![provider.route("research")];
    let hub = Hub::start(home.path(), routes, Limits::default()).await;
    let token = hub.issue(grant("build", &["research"]));
    let worker = Worker::connect(hub.connection(&token.token), "talk").await;
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    // A lost answer, whose use nobody knows, holds nothing back either.
    let lost = worker.post(&worker.attempt("attempt-1")).send().await;
    eventually("the second request", || provider.asked() == 2).await;
    drop(lost);
    eventually("its end", || last(home.path()).state == State::Interrupted).await;
    for _ in 0..2 {
        assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    }
    let used = psys_model_relay::spent(home.path()).unwrap();
    assert_eq!(used(&token.id), 3 * 900_005);
    let ended = records(home.path()).into_iter();
    let ended = ended.filter(|one| one.state == State::Completed);
    assert!(ended.map(|one| one.charged_tokens).eq([900_005; 3]));
    hub.stop().await;
}

#[tokio::test]
async fn receipts_of_two_workers_add_up_to_what_the_hub_counted() {
    let home = tempfile::tempdir().unwrap();
    let replies = vec![thinking(), answer(12, 5), answer(3, 4)];
    let provider = Provider::start(replies).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let tokens = ["build", "gpu"].map(|name| hub.issue(grant(name, &["research"])));
    let build = Worker::connect(hub.connection(&tokens[0].token), "talk").await;
    let gpu = Worker::connect(hub.connection(&tokens[1].token), "talk").await;
    // One worker is interrupted while the other one goes on.
    let lost = build
        .post(&build.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    eventually("the first request", || provider.asked() == 1).await;
    let whole = gpu.post(&gpu.attempt("attempt-1")).send().await.unwrap();
    whole.text().await.unwrap();
    drop(lost);
    build.connection.stop("attempt-1").await.unwrap();
    let next = build
        .post(&build.attempt("attempt-2"))
        .send()
        .await
        .unwrap();
    next.text().await.unwrap();

    let used = psys_model_relay::spent(home.path()).unwrap();
    let first = build.record("attempt-1").await;
    assert_eq!(first.state, State::Interrupted);
    let second = build.record("attempt-2").await;
    assert_eq!(
        used(&tokens[0].id),
        first.charged_tokens + second.charged_tokens
    );
    assert_eq!(second.charged_tokens, 7);
    assert_eq!(
        used(&tokens[1].id),
        gpu.record("attempt-1").await.charged_tokens
    );
    hub.stop().await;
}

#[tokio::test]
async fn a_token_and_an_api_key_each_have_a_limit_of_requests_at_once() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![Reply::Silent, Reply::Silent, answer(1, 1)]).await;
    let limits = Limits {
        per_account: 2,
        clients: 1,
    };
    let hub = Hub::start(home.path(), vec![provider.route("research")], limits).await;
    let mut single = grant("build", &["research"]);
    single.max_concurrent = 1;
    let build = hub.worker(single).await;
    let gpu = hub.worker(grant("gpu", &["research"])).await;
    let laptop = hub.worker(grant("laptop", &["research"])).await;
    let busy = Err(ModelError::Later {
        after_ms: Some(1000),
    });
    let first = build
        .post(&build.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    assert_eq!(build.ask().await.1, busy);
    let second = gpu.post(&gpu.attempt("attempt-1")).send().await.unwrap();
    assert_eq!(laptop.ask().await.1, busy);
    eventually("both requests", || provider.asked() == 2).await;
    drop((first, second));
    eventually("both ends", || provider.closed() == 2).await;
    build.connection.stop("attempt-1").await.unwrap();
    gpu.connection.stop("attempt-1").await.unwrap();
    assert_eq!(laptop.ask().await.1, Ok(Stop::Done));
    hub.stop().await;
}

/// Forwards to the hub and can cut every connection open at that moment.
async fn cable(hub: &str) -> (String, Arc<Notify>) {
    let target = hub.strip_prefix("http://").unwrap().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cut = Arc::new(Notify::new());
    let cutting = cut.clone();
    tokio::spawn(async move {
        while let Ok((mut near, _)) = listener.accept().await {
            let (target, cut) = (target.clone(), cutting.clone());
            tokio::spawn(async move {
                let mut far = TcpStream::connect(target).await.unwrap();
                tokio::select! {
                    _ = copy_bidirectional(&mut near, &mut far) => {}
                    () = cut.notified() => {}
                }
            });
        }
    });
    (url, cut)
}

#[tokio::test]
async fn a_broken_connection_is_asked_about_and_a_begun_answer_is_not_repeated() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![Reply::Silent, beginning()]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let issued = hub.issue(grant("build", &["research"]));
    let (url, cut) = cable(&hub.url).await;
    let connection = HubConnection {
        url,
        ..hub.connection(&issued.token)
    };
    let worker = Worker::connect(connection, "talk").await;

    // The hub confirms that this one ended before any answer.
    let cutting = async {
        eventually("the first request", || provider.asked() == 1).await;
        cut.notify_waiters();
    };
    let ((_, end), ()) = tokio::join!(worker.ask(), cutting);
    assert_eq!(end, Err(ModelError::Later { after_ms: None }));

    let wire = worker.gateway.wire(&request(MODEL)).unwrap();
    let cancel = Cancel::default();
    let mut stream = worker.gateway.send(&wire, &cancel).await.unwrap();
    loop {
        if let Piece::Text(text) = stream.next().await.unwrap().unwrap() {
            assert_eq!(text, "Hel");
            break;
        }
    }
    cut.notify_waiters();
    let error = loop {
        match stream.next().await.unwrap() {
            Ok(piece) => assert!(matches!(piece, Piece::Usage(_))),
            Err(error) => break error,
        }
    };
    let shown = worker.gateway.diagnostic(&error).unwrap();
    assert!(shown.text.contains("outcome is unknown"), "{error:?}");
    assert_eq!(provider.asked(), 2);
    let record = last(home.path());
    assert_eq!((record.state, record.began), (State::Interrupted, true));
    assert_eq!(record.error, Some(ErrorData::Cancelled));
    // The worker can still read the receipt of the lost stream.
    assert_eq!(worker.record(&record.attempt_id).await, record);
    hub.stop().await;
}

#[tokio::test]
async fn a_stopping_hub_ends_running_requests_and_keeps_their_receipts() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![thinking()]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let worker = hub.worker(grant("build", &["research"])).await;
    let open = worker
        .post(&worker.attempt("attempt-1"))
        .send()
        .await
        .unwrap();
    eventually("the request arrives", || provider.asked() == 1).await;
    // Two hubs would each count only their own use.
    assert!(Relay::open(home.path(), vec![], Limits::default(), |_| {}).is_err());
    hub.stop().await;
    assert_eq!(last(home.path()).state, State::Interrupted);
    eventually("the provider is released", || provider.closed() == 1).await;
    drop(open);
}

#[tokio::test]
async fn a_lan_needs_tls_and_a_worker_trusts_the_named_authority_only() {
    for address in ["0.0.0.0:0", "[::]:0", "8.8.8.8:0"] {
        let door = Door::open(address.parse().unwrap(), None, true).await;
        let error = door.err().unwrap();
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{address}"
        );
    }
    let home = tempfile::tempdir().unwrap();
    let signed = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
    let files = Certificate {
        chain: home.path().join("hub.pem"),
        key: home.path().join("hub.key"),
    };
    std::fs::write(&files.chain, signed.cert.pem()).unwrap();
    std::fs::write(&files.key, signed.signing_key.serialize_pem()).unwrap();
    let provider = Provider::start(vec![answer(1, 1)]).await;
    let state = home.path().join("state");
    let routes = vec![provider.route("research")];
    let relay = Relay::open(&state, routes, Limits::default(), |_| {}).unwrap();
    let door = Door::open("127.0.0.1:0".parse().unwrap(), Some(&files), false);
    let hub = Hub::on(relay, door.await.unwrap(), "https");
    let issued = hub.issue(grant("build", &["research"]));
    let mut connection = hub.connection(&issued.token);
    assert!(connection.routes().await.is_err());
    connection.authority = Some(files.chain.clone());
    let worker = Worker::connect(connection, "talk").await;
    assert_eq!(worker.ask().await.1, Ok(Stop::Done));
    hub.stop().await;
}

/// A hub whose answer has a piece that this worker cannot read.
#[tokio::test]
async fn an_unreadable_piece_never_ends_as_a_whole_answer() {
    let home = tempfile::tempdir().unwrap();
    let provider = Provider::start(vec![answer(12, 5)]).await;
    let hub = Hub::start(
        home.path(),
        vec![provider.route("research")],
        Limits::default(),
    )
    .await;
    let issued = hub.issue(grant("build", &["research"]));
    let target = hub.url.strip_prefix("http://").unwrap().to_owned();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((near, _)) = listener.accept().await {
            let far = TcpStream::connect(&target).await.unwrap();
            tokio::spawn(async move {
                let ((mut ask, mut tell), (mut hear, mut send)) =
                    (near.into_split(), far.into_split());
                tokio::spawn(async move { tokio::io::copy(&mut ask, &mut send).await });
                let mut part = vec![0; 65_536];
                while let Ok(n @ 1..) = hear.read(&mut part).await {
                    // The same length keeps the HTTP framing valid.
                    let text =
                        String::from_utf8_lossy(&part[..n]).replace("\"piece\"", "\"novel\"");
                    tell.write_all(text.as_bytes()).await.unwrap();
                }
            });
        }
    });
    let connection = HubConnection {
        url,
        ..hub.connection(&issued.token)
    };
    let worker = Worker::connect(connection, "talk").await;
    let (_, end) = worker.ask().await;
    let error = end.unwrap_err();
    let shown = worker.gateway.diagnostic(&error).unwrap();
    assert!(shown.text.contains("outcome is unknown"), "{error:?}");
    assert_eq!(provider.asked(), 1);
    hub.stop().await;
}

#[tokio::test]
async fn a_probe_through_the_hub_measures_thinking_and_holds_for_its_route_only() {
    let home = tempfile::tempdir().unwrap();
    let end = serde_json::json!({"model":MODEL,"choices":[{"index":0,
        "delta":{"content":"391"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":9,"completion_tokens":3,
            "completion_tokens_details":{"reasoning_tokens":0}}});
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {end}\n\ndata: [DONE]\n\n"
    );
    let replies = (0..8).map(|_| Reply::Whole(reply.clone())).collect();
    let provider = Provider::start(replies).await;
    let routes = vec![provider.route("research"), provider.route("other")];
    let hub = Hub::start(home.path(), routes, Limits::default()).await;
    let first = hub.worker(grant("build", &["research"])).await;
    let second = hub.worker(grant("build", &["other"])).await;

    let place = first.gateway.route_key(MODEL).await.unwrap();
    let registry = Registry::new(home.path().join("models"), |_| {});
    let model = Registration {
        name: "fixture".into(),
        route: place.clone(),
        metadata: None,
        options: vec![Capability::Answer, Capability::ThinkingOff],
    };
    let cancel = Cancel::default();
    let probed = registry.register(&model, &first.gateway, &cancel);
    let record = Arc::new(probed.await.unwrap());
    assert_eq!(record.verdict(&Capability::ThinkingOff), Verdict::Verified);

    assert!(!place.same_place(&second.gateway.route_key(MODEL).await.unwrap()));
    let off = psys_types::Request {
        effort: "none".into(),
        ..request(MODEL)
    };
    let bound = first.gateway.verified(vec![record.clone()]);
    assert!(bound.wire(&off).is_ok());
    let bound = second.gateway.verified(vec![record]);
    assert!(bound.wire(&off).is_err());
    hub.stop().await;
}
