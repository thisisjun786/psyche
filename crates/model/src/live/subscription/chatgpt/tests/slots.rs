// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn renewed(seen: &Seen) -> Reply {
    assert_eq!(seen.path, "/oauth/token");
    ok(json!({
        "access_token": token("new", "acct-1", NOW + 7200),
        "refresh_token": "refresh-new",
    }))
}

fn owned(server: &Server, file: &Path, clock: &Arc<Fixed>) -> Arc<Account> {
    Account::owned("one".into(), file.into(), server.endpoints())
        .unwrap()
        .at(clock.read())
}

fn error(result: Result<Credential, AuthError>) -> AuthError {
    result.err().expect("no credential")
}

#[tokio::test]
async fn an_expiring_token_is_renewed_once_and_stored_before_use() {
    let server = Server::start(renewed).await;
    let folder = tempfile::tempdir().unwrap();
    let old = token("old", "acct-1", NOW + 600);
    let file = slot(folder.path(), "one", &old, "acct-1");
    let clock = Fixed::new();
    // Two processes share the file. Each has its own memory.
    let (a, b) = (owned(&server, &file, &clock), owned(&server, &file, &clock));
    assert_eq!(a.credential().await.unwrap().token, old);
    assert_eq!(server.count("/oauth/token"), 0);
    clock.advance(400);
    let (x, y, z) = tokio::join!(a.credential(), b.credential(), a.credential());
    let new = token("new", "acct-1", NOW + 7200);
    for credential in [x, y, z] {
        assert_eq!(credential.unwrap().token, new);
    }
    let requests = server.to("/oauth/token");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].json(),
        json!({"client_id":CLIENT_ID,"grant_type":"refresh_token","refresh_token":"refresh-one"})
    );
    let stored = fs::read_to_string(&file).unwrap();
    assert!(stored.contains(&new) && stored.contains("refresh-new"));
    #[cfg(unix)]
    assert_eq!(mode(&file), 0o600);
}

#[tokio::test]
async fn a_cancelled_request_does_not_lose_the_renewed_sign_in() {
    let server = Server::start(renewed).await;
    let folder = tempfile::tempdir().unwrap();
    let file = slot(folder.path(), "one", &token("old", "acct-1", NOW), "acct-1");
    let account = owned(&server, &file, &Fixed::new());
    {
        let mut waiting = Box::pin(account.credential());
        // Start the renewal, then drop the request that asked for it.
        assert!(futures_poll(&mut waiting).await);
    }
    let credential = account.credential().await.unwrap();
    assert_eq!(credential.token, token("new", "acct-1", NOW + 7200));
    assert_eq!(server.count("/oauth/token"), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn a_full_disk_or_an_outage_does_not_lose_the_renewed_sign_in() {
    use std::os::unix::fs::PermissionsExt;
    let calls = AtomicU64::new(0);
    let server = Server::start(move |seen| match calls.fetch_add(1, Ordering::SeqCst) {
        0 => renewed(seen),
        1 => status("503 Service Unavailable", ""),
        _ => {
            assert_eq!(seen.json()["refresh_token"], "refresh-new");
            ok(json!({"access_token": token("last", "acct-1", NOW + 99_999)}))
        }
    })
    .await;
    let folder = tempfile::tempdir().unwrap();
    let file = slot(folder.path(), "one", &token("old", "acct-1", NOW), "acct-1");
    let clock = Fixed::new();
    let account = owned(&server, &file, &clock);
    drop(store::lock(&file).await.unwrap());
    let writable = |mode| {
        let parent = file.parent().unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(mode)).unwrap();
    };
    writable(0o500);
    let new = token("new", "acct-1", NOW + 7200);
    assert_eq!(account.credential().await.unwrap().token, new);
    assert!(!fs::read_to_string(&file).unwrap().contains(&new));
    clock.advance(7200);
    assert_eq!(error(account.credential().await), AuthError::Temporary);
    writable(0o700);
    let last = token("last", "acct-1", NOW + 99_999);
    assert_eq!(account.credential().await.unwrap().token, last);
    assert!(fs::read_to_string(&file).unwrap().contains(&last));
}

/// Poll once and report whether the future is still pending.
async fn futures_poll<F: Future + Unpin>(future: &mut F) -> bool {
    std::future::poll_fn(|context| {
        std::task::Poll::Ready(std::pin::Pin::new(&mut *future).poll(context).is_pending())
    })
    .await
}

#[tokio::test]
async fn an_ended_sign_in_differs_from_an_outage() {
    for (line, body, expected) in [
        (
            "400 Bad Request",
            json!({"error":"invalid_grant","error_description":"secret-detail"}),
            AuthError::SignInRequired,
        ),
        (
            "401 Unauthorized",
            json!({"error":{"code":"refresh_token_reused"}}),
            AuthError::SignInRequired,
        ),
        ("503 Service Unavailable", json!({}), AuthError::Temporary),
        // The reply must belong to the account that asked.
        (
            "200 OK",
            json!({"access_token": token("x", "acct-2", NOW + 7200)}),
            AuthError::SignInRequired,
        ),
    ] {
        let server = Server::start(move |_| status(line, &body)).await;
        let folder = tempfile::tempdir().unwrap();
        let file = slot(folder.path(), "one", &token("old", "acct-1", NOW), "acct-1");
        let before = fs::read(&file).unwrap();
        let account = owned(&server, &file, &Fixed::new());
        assert_eq!(error(account.credential().await), expected);
        assert_eq!(fs::read(&file).unwrap(), before);
    }
}

#[tokio::test]
async fn damaged_missing_or_shared_slot_files_are_refused() {
    let server = Server::start(renewed).await;
    let folder = tempfile::tempdir().unwrap();
    let clock = Fixed::new();
    let absent = folder.path().join("none/chatgpt.json");
    let account = owned(&server, &absent, &clock);
    assert_eq!(error(account.credential().await), AuthError::SignInRequired);
    let file = slot(folder.path(), "one", &token("t", "a", NOW + 9999), "a");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let account = owned(&server, &file, &clock);
        assert_eq!(error(account.credential().await), AuthError::Storage);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(&file, "{").unwrap();
    let account = owned(&server, &file, &clock);
    assert_eq!(error(account.credential().await), AuthError::Storage);
    assert_eq!(server.count("/oauth/token"), 0);
}

fn codex(home: &Path, access: &str, extra: Value) {
    let mut auth = json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": "sk-must-never-be-used",
        "tokens": {"id_token": "", "access_token": access, "refresh_token": "codex-refresh", "account_id": "acct-1"},
        "last_refresh": "2026-12-28T00:00:00Z",
    });
    for (key, value) in extra.as_object().unwrap() {
        auth[key] = value.clone();
    }
    fs::write(home.join("auth.json"), auth.to_string()).unwrap();
}

/// Names, contents and modification times.
fn snapshot(home: &Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut files: Vec<_> = fs::read_dir(home)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .map(|path| {
            let modified = fs::metadata(&path).unwrap().modified().unwrap();
            (path.clone(), fs::read(&path).unwrap(), modified)
        })
        .collect();
    files.sort();
    files
}

#[tokio::test]
async fn a_linked_codex_folder_is_read_but_never_changed_or_renewed() {
    let server = Server::start(renewed).await;
    let home = tempfile::tempdir().unwrap();
    let first = token("codex-1", "acct-1", NOW + 600);
    codex(home.path(), &first, json!({}));
    let clock = Fixed::new();
    let account = Account::linked("codex".into(), home.path().into(), server.endpoints())
        .unwrap()
        .at(clock.read());
    let before = snapshot(home.path());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Even creating a lock beside the file would fail now.
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o500)).unwrap();
    }
    let credential = account.credential().await.unwrap();
    assert_eq!(credential.token, first);
    // Its expiry and a refused token are both left for Codex to resolve.
    account.refuse(&credential).await;
    assert_eq!(error(account.credential().await), AuthError::LinkedExpired);
    clock.advance(601);
    assert_eq!(error(account.credential().await), AuthError::LinkedExpired);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert_eq!(snapshot(home.path()), before);
    assert_eq!(server.count("/oauth/token"), 0);
    // Codex renews its own sign-in and the slot follows without a restart.
    let second = token("codex-2", "acct-1", NOW + 9999);
    codex(home.path(), &second, json!({}));
    assert_eq!(account.credential().await.unwrap().token, second);
}

#[tokio::test]
async fn a_codex_folder_with_an_api_key_is_not_a_subscription() {
    let home = tempfile::tempdir().unwrap();
    let account =
        Account::linked("codex".into(), home.path().into(), Endpoints::default()).unwrap();
    assert_eq!(
        error(account.credential().await),
        AuthError::NotSubscription
    );
    for extra in [
        json!({"auth_mode":"apikey"}),
        json!({"auth_mode":null,"tokens":null}),
    ] {
        codex(home.path(), "unused", extra);
        assert_eq!(
            error(account.credential().await),
            AuthError::NotSubscription
        );
    }
}

#[test]
fn a_psyche_sign_in_can_never_replace_the_codex_file() {
    let home = tempfile::tempdir().unwrap();
    codex(home.path(), "theirs", json!({}));
    let before = snapshot(home.path());
    let tokens = oauth::Tokens {
        access: "ours".into(),
        refresh: "ours".into(),
        account: "ours".into(),
        fedramp: false,
    };
    let target = home.path().join("auth.json");
    assert_eq!(store::write(&target, &tokens), Err(AuthError::Storage));
    assert_eq!(snapshot(home.path()), before);
}

#[test]
fn a_reading_keeps_windows_and_notices_credits() {
    let usage = |credits: Value| {
        Reading::usage(&json!({
            "rate_limit": {
                "allowed": true, "limit_reached": false,
                "primary_window": {"used_percent": 20, "limit_window_seconds": 18000, "reset_at": NOW},
                "secondary_window": {"used_percent": 70.5, "limit_window_seconds": 604800, "reset_at": NOW},
            },
            "credits": credits,
        }))
        .unwrap()
    };
    let reading = usage(json!({"has_credits": false, "unlimited": false}));
    let used: Vec<_> = reading
        .windows
        .iter()
        .map(|(_, w)| (w.used, w.weekly))
        .collect();
    assert_eq!(used, [(0.2, false), (0.705, true)]);
    assert_eq!(reading.windows[0].1.reset_at, Some(NOW * 1000));
    assert!(!reading.payable && reading.reached.is_empty());
    // Unknown credits count as credits.
    for credits in [
        json!(null),
        json!({"has_credits": true}),
        json!({"has_credits": false, "unlimited": true}),
    ] {
        assert!(usage(credits).payable);
    }
    let closed = Reading::usage(&json!({"rate_limit":{"allowed":false},
        "credits":{"has_credits":false}}))
    .unwrap();
    assert_eq!(closed.reached, [(None, None)]);
    // An account that can go on with credits has not reached its end.
    let paid = json!({"rate_limit":{"allowed":false},"credits":{"has_credits":true}});
    assert!(Reading::usage(&paid).unwrap().reached.is_empty());
    assert_eq!(Reading::usage(&json!({"unexpected":true})), None);
}

#[test]
fn a_cutoff_on_an_unnamed_allowance_follows_the_setting() {
    let folder = tempfile::tempdir().unwrap();
    let at = |percent| {
        let settings = crate::live::Subscription {
            provider: crate::live::Provider::ChatGpt,
            sign_ins: vec![],
            pin: None,
            order: vec![],
            program: None,
            state: Some(folder.path().into()),
            oauth: None,
            cutoff: crate::live::subscription::Cutoff::percent(percent),
        };
        let sign_in = crate::live::SignIn {
            account: "a".into(),
            directory: None,
            managed: true,
        };
        crate::live::subscription::slots::Slot::new(&settings, &sign_in)
    };
    let reset = crate::live::subscription::clock::now() / 1000 + 9000;
    let read = |used: u64| {
        let reading = Reading::usage(&json!({
            "rate_limit": {"allowed": true, "limit_reached": false,
                "primary_window": {"used_percent": 10, "reset_at": reset}},
            "additional_rate_limits": [{"limit_name": "codex_other", "rate_limit": {
                "allowed": used < 100, "limit_reached": used == 100,
                "primary_window": {"used_percent": used, "reset_at": reset}}}],
            "credits": {"has_credits": true},
        }));
        let slot = at(98.0);
        slot.belongs_to("me");
        reading.unwrap().tell(&slot, "me");
    };
    read(98);
    assert!(at(98.0).limited("gpt-6-luna").is_some());
    assert_eq!(at(100.0).limited("gpt-6-luna"), None);
    read(100);
    assert!(at(100.0).limited("gpt-6-luna").is_some());
}
