// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn granted(seen: &Seen) -> Reply {
    assert_eq!(seen.path, "/oauth/token");
    ok(json!({
        "access_token": token("first", "acct-1", NOW + 3600),
        "refresh_token": "refresh-first",
        "id_token": token("identity", "acct-1", NOW + 3600),
    }))
}

/// A slot that nothing has signed in to yet, and its folder.
fn unsigned(endpoints: Endpoints) -> (tempfile::TempDir, PathBuf, Login) {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("slots/one/chatgpt.json");
    let login = Login::new(endpoints, file.clone()).unwrap();
    (folder, file, login)
}

fn field(form: &str, name: &str) -> String {
    let url = reqwest::Url::parse(&format!("http://localhost/?{form}")).unwrap();
    url.query_pairs()
        .find(|(key, _)| key == name)
        .unwrap_or_else(|| panic!("{name} is missing"))
        .1
        .into_owned()
}

/// Real sockets and paused time do not mix, so poll quickly instead.
fn hurry(mut login: DeviceLogin) -> DeviceLogin {
    assert!(login.pace.interval >= Duration::from_secs(1));
    login.pace = oauth::Pace {
        interval: Duration::from_millis(5),
        slower: Duration::from_millis(5),
        patience: Duration::from_millis(500),
    };
    login
}

async fn get(url: &str) -> (u16, String) {
    let url = reqwest::Url::parse(url).unwrap();
    let client = crate::live::http_client(&url).unwrap().build().unwrap();
    let response = client.get(url).send().await.unwrap();
    (
        response.status().as_u16(),
        String::from_utf8(response.bytes().await.unwrap().to_vec()).unwrap(),
    )
}

#[tokio::test]
async fn browser_sign_in_proves_the_challenge_and_stores_a_private_slot() {
    let server = Server::start(granted).await;
    let (_folder, file, login) = unsigned(server.endpoints());
    let login = login.on_ports(&[0]).browser().await.unwrap();
    let query = login.url.split_once('?').unwrap().1.to_owned();
    assert!(
        login
            .url
            .starts_with(&format!("{}/oauth/authorize?", server.root))
    );
    assert_eq!(field(&query, "originator"), "psyche");
    assert_eq!(field(&query, "code_challenge_method"), "S256");
    assert_eq!(
        field(&query, "scope"),
        "openid profile email offline_access"
    );
    let (redirect, state) = (field(&query, "redirect_uri"), field(&query, "state"));
    let finish = tokio::spawn(login.finish());

    // A spare silent connection, a stray page and a forged state change nothing.
    let port = reqwest::Url::parse(&redirect).unwrap().port().unwrap();
    let _spare = tokio::net::TcpStream::connect(("127.0.0.1", port)).await;
    assert_eq!(
        get(&format!("http://127.0.0.1:{port}/favicon.ico")).await.0,
        404
    );
    assert_eq!(
        get(&format!("{redirect}?code=evil&state=other")).await.0,
        400
    );
    assert!(!finish.is_finished());
    let (status, page) = get(&format!("{redirect}?code=the%2Bcode&state={state}")).await;
    assert_eq!(status, 200);
    assert!(page.contains("Signed in"));

    finish.await.unwrap().unwrap();
    let form = server.to("/oauth/token").remove(0).body;
    assert_eq!(field(&form, "grant_type"), "authorization_code");
    assert_eq!(field(&form, "code"), "the+code");
    assert_eq!(field(&form, "redirect_uri"), redirect);
    assert_eq!(
        oauth::challenge(&field(&form, "code_verifier")),
        field(&query, "code_challenge")
    );
    #[cfg(unix)]
    {
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);
    }
    let account = Account::owned("one".into(), file, server.endpoints())
        .unwrap()
        .at(Fixed::new().read());
    let credential = account.credential().await.unwrap();
    assert_eq!(credential.token, token("first", "acct-1", NOW + 3600));
    assert_eq!(credential.account, "acct-1");
}

#[tokio::test]
async fn a_declined_browser_sign_in_ends_without_an_exchange() {
    let server = Server::start(granted).await;
    let (_folder, file, login) = unsigned(server.endpoints());
    let login = login.on_ports(&[0]).browser().await.unwrap();
    let query = login.url.split_once('?').unwrap().1.to_owned();
    let (redirect, state) = (field(&query, "redirect_uri"), field(&query, "state"));
    let finish = tokio::spawn(login.finish());
    get(&format!("{redirect}?error=access_denied&state={state}")).await;
    assert_eq!(finish.await.unwrap().err(), Some(AuthError::Denied));
    assert_eq!(server.count("/oauth/token"), 0);
    assert!(!file.exists());
}

#[tokio::test]
async fn a_busy_port_falls_back_and_two_busy_ports_are_reported() {
    let held = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let busy = held.local_addr().unwrap().port();
    let login = |ports: &[u16]| unsigned(Endpoints::default()).2.on_ports(ports);
    let opened = login(&[busy, 0]).browser().await.unwrap();
    assert!(!opened.url.contains(&format!("%3A{busy}%2F")));
    assert_eq!(
        login(&[busy, busy]).browser().await.err(),
        Some(AuthError::PortsBusy)
    );
}

#[tokio::test]
async fn a_device_code_waits_for_the_user_and_uses_the_issued_verifier() {
    let polls = AtomicU64::new(0);
    let server = Server::start(move |seen| match seen.path.as_str() {
        "/api/accounts/deviceauth/usercode" => {
            assert_eq!(seen.json(), json!({"client_id": CLIENT_ID}));
            // The service sends the interval as text.
            ok(json!({"device_auth_id":"device-1","user_code":"ABCD-1234","interval":"5"}))
        }
        "/api/accounts/deviceauth/token" => {
            assert_eq!(
                seen.json(),
                json!({"device_auth_id":"device-1","user_code":"ABCD-1234"})
            );
            match polls.fetch_add(1, Ordering::SeqCst) {
                0 => status("403 Forbidden", "{}"),
                1 => status("404 Not Found", "{}"),
                2 => status("400 Bad Request", json!({"error":{"code":"slow_down"}})),
                3 => status("503 Service Unavailable", ""),
                _ => ok(json!({
                    "authorization_code":"device-code",
                    "code_challenge":"unused",
                    "code_verifier":"device-verifier",
                })),
            }
        }
        _ => granted(seen),
    })
    .await;
    let (_folder, file, login) = unsigned(server.endpoints());
    let login = login.device().await.unwrap();
    assert_eq!(login.user_code, "ABCD-1234");
    assert_eq!(
        login.verification_url,
        format!("{}/codex/device", server.root)
    );
    hurry(login).finish().await.unwrap();
    assert!(store::read(&file).is_ok());
    let form = server.to("/oauth/token").remove(0).body;
    assert_eq!(field(&form, "code"), "device-code");
    assert_eq!(field(&form, "code_verifier"), "device-verifier");
    assert_eq!(
        field(&form, "redirect_uri"),
        format!("{}/deviceauth/callback", server.root)
    );
}

#[tokio::test]
async fn device_codes_can_be_unavailable_declined_or_expire() {
    let usercode = |seen: &Seen| {
        seen.path
            .ends_with("usercode")
            .then(|| ok(json!({"device_auth_id":"d","usercode":"AB-12","interval":"60"})))
    };
    let server = Server::start(|_| status("404 Not Found", "")).await;
    let (_folder, _file, login) = unsigned(server.endpoints());
    assert_eq!(
        login.device().await.err(),
        Some(AuthError::DeviceCodeUnavailable)
    );
    for (answer, error) in [
        ("401 Unauthorized", AuthError::Denied),
        ("403 Forbidden", AuthError::TimedOut),
    ] {
        let server =
            Server::start(move |seen| usercode(seen).unwrap_or_else(|| status(answer, "{}"))).await;
        let (_folder, file, login) = unsigned(server.endpoints());
        let result = hurry(login.device().await.unwrap()).finish().await;
        assert_eq!(result.err(), Some(error));
        assert!(!file.exists());
    }
    // A code that could move the terminal cursor is never shown.
    let server = Server::start(|_| ok(json!({"device_auth_id":"d","user_code":"\u{1b}[2J"}))).await;
    let (_folder, _file, login) = unsigned(server.endpoints());
    assert_eq!(login.device().await.err(), Some(AuthError::Temporary));
}

#[tokio::test]
async fn a_failed_exchange_never_repeats_the_servers_text() {
    for line in ["400 Bad Request", "500 Internal Server Error"] {
        let server = Server::start(move |_| status(line, "leaked-token")).await;
        let (_folder, file, login) = unsigned(server.endpoints());
        let login = login.on_ports(&[0]).browser().await.unwrap();
        let query = login.url.split_once('?').unwrap().1.to_owned();
        let (redirect, state) = (field(&query, "redirect_uri"), field(&query, "state"));
        let finish = tokio::spawn(login.finish());
        get(&format!("{redirect}?code=c&state={state}")).await;
        let error = finish.await.unwrap().err().unwrap();
        assert!(!format!("{error} {error:?}").contains("leaked"));
        assert!(!file.exists());
    }
}
