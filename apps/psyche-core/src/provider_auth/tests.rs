// SPDX-License-Identifier: AGPL-3.0-only
//! Scripted clients in a temporary home. No account, keychain or provider is
//! involved.
#![cfg(unix)]
use super::*;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    /// A client that writes down its arguments and folder, then runs `script`.
    fn client(&self, name: &str, script: &str) {
        let program = self.path().join(name);
        let log = self.path().join("calls");
        let text = format!(
            "#!/bin/sh\nfolder=${{CLAUDE_CONFIG_DIR:-$CODEX_HOME}}\necho \"$* in $folder\" >> '{}'\n{script}\n",
            log.display()
        );
        // Another test's new process can inherit a file that this one still
        // writes, and nobody can run it until then. So another program writes it.
        let mut copy = std::process::Command::new("tee")
            .arg(&program)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut copy.stdin.take().unwrap(), text.as_bytes()).unwrap();
        assert!(copy.wait().unwrap().success());
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.path().join("calls")).unwrap_or_default()
    }

    fn accounts(&self) -> Accounts {
        self.with(None)
    }

    fn with(&self, listed: Option<Value>) -> Accounts {
        let root = self.path().to_owned();
        Accounts::reading(Arc::new(move |name| {
            let under = |name: &str| root.join(name).to_str().map(String::from);
            Ok(match name {
                "HOME" | "USERPROFILE" => under("user"),
                "PSYCHE_HOME" => under("psyche"),
                "PSYCHE_CLAUDE_CLI" => under("claude"),
                "PSYCHE_CODEX_CLI" => under("codex"),
                "PSYCHE_ANTIGRAVITY_BIN" => under("agy"),
                subscription::SETTING => listed.as_ref().map(ToString::to_string),
                _ => None,
            })
        }))
    }

    fn saved(&self) -> Value {
        let file = self.path().join("psyche/subscriptions/accounts.json");
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
    }
}

const CLAUDE: &str = r#"case $2 in
login) echo '{"claudeAiOauth":{"accessToken":"secret-marker"}}' > "$folder/.credentials.json" ;;
logout) rm "$folder/.credentials.json" ;;
esac"#;

fn login(provider: &str, account: Option<&str>) -> Request {
    Request::Login {
        provider: provider.into(),
        account: account.map(Into::into),
    }
}

fn logout(provider: &str, account: Option<&str>) -> Request {
    Request::Logout {
        provider: provider.into(),
        account: account.map(Into::into),
    }
}

#[tokio::test]
async fn accounts_added_by_signing_in_can_be_ordered_and_removed() {
    let home = Home::new();
    home.client("claude", CLAUDE);
    let user = home.path().join("user/.claude");
    fs::create_dir_all(&user).unwrap();
    fs::write(user.join(".credentials.json"), r#"{"claudeAiOauth":{}}"#).unwrap();
    let accounts = home.accounts();
    for name in ["work", "Home 2"] {
        let said = accounts.act(&login("claude", Some(name))).await.unwrap();
        assert!(said.starts_with(&format!("Signed in to claude (account: {name}).")));
    }
    // The person's own sign-in still takes part, before the new ones.
    let saved = home.saved();
    let listed = saved["claude"]["accounts"].as_array().unwrap();
    assert_eq!(listed[0], json!({"account":"claude"}));
    assert_eq!(listed[1]["account"], "work");
    let slot = home.path().join("psyche/subscriptions/claude/work");
    assert_eq!(listed[1]["config_dir"], json!(slot));
    let mode = fs::metadata(&slot).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);

    let pin = Request::Pin {
        provider: "claude".into(),
        account: "work".into(),
    };
    let order = Request::Order {
        provider: "claude".into(),
        accounts: vec!["Home 2".into(), "claude".into()],
    };
    assert_eq!(accounts.effect(&pin).await, Effect::DidNotHappen);
    accounts.act(&pin).await.unwrap();
    accounts.act(&order).await.unwrap();
    // Another process reads the same choice.
    let settings = subscription::settings(Provider::Claude, home.accounts().lookup()).unwrap();
    assert_eq!(settings.pin.as_deref(), Some("work"));
    assert_eq!(settings.order, ["Home 2", "claude"]);
    assert_eq!(accounts.effect(&pin).await, Effect::Happened);
    assert_eq!(accounts.effect(&order).await, Effect::Happened);
    let status = accounts.act(&Request::Status).await.unwrap();
    assert!(
        status.contains("claude | work | ready; pinned\n"),
        "{status}"
    );
    assert!(status.contains("claude | Home 2 | ready; number 1 in order\n"));
    assert!(status.contains("chatgpt | chatgpt | sign in again\n"));
    let unknown = Request::Pin {
        provider: "claude".into(),
        account: "other".into(),
    };
    assert!(accounts.act(&unknown).await.is_err());

    // The variable replaces the file, which then cannot be changed.
    let fixed = home.with(Some(json!({"claude":[{"account":"only"}]})));
    let settings = subscription::settings(Provider::Claude, fixed.lookup()).unwrap();
    assert_eq!((settings.sign_ins.len(), settings.pin), (1, None));
    let unpin = Request::Unpin {
        provider: "claude".into(),
    };
    let refused = fixed.act(&unpin).await.unwrap_err();
    assert!(refused.contains(subscription::SETTING));
    assert!(fixed.act(&login("claude", Some("new"))).await.is_err());

    // Without a name, nobody guesses which one to end.
    assert!(accounts.act(&logout("claude", None)).await.is_err());
    assert_eq!(
        accounts.effect(&logout("claude", Some("work"))).await,
        Effect::DidNotHappen
    );
    let said = accounts.act(&logout("claude", Some("work"))).await.unwrap();
    assert_eq!(said, "Signed out of claude (account: work).");
    assert_eq!(
        accounts.effect(&logout("claude", Some("work"))).await,
        Effect::Happened
    );
    assert!(!slot.exists() && user.join(".credentials.json").exists());
    let saved = home.saved();
    assert_eq!(saved["claude"]["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(saved["claude"]["pin"], Value::Null);
    accounts.act(&unpin).await.unwrap();
    assert!(
        home.calls()
            .contains(&format!("auth logout in {}", slot.display()))
    );
    assert!(!home.saved().to_string().contains("secret-marker"));
    let status = accounts.act(&Request::Status).await.unwrap();
    assert!(!status.contains("secret-marker"));
}

#[tokio::test]
async fn a_code_reaches_the_model_and_the_sign_in_goes_on_behind_it() {
    let home = Home::new();
    let script = r#"[ "$1" = login ] || exit 0
echo "Hello person@example.invalid"
echo "https://auth.openai.com/codex/device"
echo "ABCD-12345"
while [ ! -f "$folder/approved" ]; do sleep 0.05; done
echo '{"auth_mode":"chatgpt","tokens":{"access_token":"secret-marker","account_id":"b"}}' > "$folder/auth.json""#;
    home.client("codex", script);
    let accounts = home.accounts();
    let request = login("codex", Some("work"));
    let said = accounts.act(&request).await.unwrap();
    assert!(
        said.starts_with("Open https://auth.openai.com/codex/device and enter the code ABCD-12345")
    );
    assert!(!said.contains("person@"));
    assert_eq!(accounts.effect(&request).await, Effect::DidNotHappen);
    let status = accounts.act(&Request::Status).await.unwrap();
    assert!(status.contains("Sign-in to codex (work): Open https://"));
    // Nothing is remembered before the person finished.
    assert!(
        !home
            .path()
            .join("psyche/subscriptions/accounts.json")
            .exists()
    );
    fs::write(
        home.path().join("psyche/subscriptions/codex/work/approved"),
        "",
    )
    .unwrap();
    let mut status = String::new();
    for _ in 0..200 {
        status = accounts.act(&Request::Status).await.unwrap();
        if status.contains("Sign-in to codex (work): Signed in") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(status.contains("codex | work | ready"), "{status}");
    assert!(!status.contains("secret-marker"));
    assert_eq!(home.saved()["codex"]["accounts"][0]["account"], "work");
}

/// Whether the process whose number `file` holds still runs.
fn runs(file: &Path) -> bool {
    let id = fs::read_to_string(file).unwrap();
    let found = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", id.trim()])
        .output()
        .unwrap();
    let state = String::from_utf8(found.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

#[tokio::test]
async fn ending_the_session_or_signing_out_ends_a_waiting_client() {
    for by_logout in [true, false] {
        let home = Home::new();
        let id = home.path().join("id");
        let script = format!(
            "[ \"$1\" = login ] || exit 0\necho $$ > '{}'\necho 'https://auth.openai.com/d ABCD-12345'\nsleep 600",
            id.display()
        );
        home.client("codex", &script);
        let accounts = home.accounts();
        accounts.act(&login("codex", Some("work"))).await.unwrap();
        assert!(runs(&id));
        if by_logout {
            // The label was never remembered, so there is no such account yet.
            let _ = accounts.act(&logout("codex", Some("work"))).await;
        } else {
            drop(accounts);
        }
        for _ in 0..200 {
            if !runs(&id) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!runs(&id), "by logout: {by_logout}");
    }
}

#[tokio::test]
async fn stopping_the_call_ends_a_client_that_has_shown_nothing_yet() {
    let home = Home::new();
    let id = home.path().join("id");
    home.client("codex", &format!("echo $$ > '{}'\nsleep 600", id.display()));
    let accounts = home.accounts();
    let request = login("codex", None);
    let call = accounts.act(&request);
    let started = async {
        while fs::read_to_string(&id)
            .unwrap_or_default()
            .trim()
            .is_empty()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    tokio::select! {
        _ = call => panic!("nothing was shown"),
        () = started => (),
    }
    for _ in 0..200 {
        if !runs(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(!runs(&id));
    let status = accounts.act(&Request::Status).await.unwrap();
    assert!(!status.contains("Sign-in to"));
}

#[tokio::test]
async fn a_failed_client_and_a_key_provider_say_what_to_do_without_a_secret() {
    let home = Home::new();
    home.client(
        "claude",
        "echo secret-marker person@example.invalid; exit 1",
    );
    let accounts = home.accounts();
    for request in [login("claude", None), logout("claude", None)] {
        let why = accounts.act(&request).await.unwrap_err();
        assert!(why.contains("official claude client did not"), "{why}");
        assert!(!why.contains("marker") && !why.contains('@'));
    }
    let said = accounts.act(&login("openai", None)).await.unwrap();
    assert!(said.contains("psyche key set openai") && said.contains("must not enter"));
    let secret = "sk-live-0123456789abcdef0123456789abcdef";
    let why = accounts.act(&login(secret, None)).await.unwrap_err();
    assert!(!why.contains("0123"));
    // No client is installed here.
    let missing = accounts.act(&login("codex", None)).await.unwrap_err();
    assert!(missing.contains("PSYCHE_CODEX_CLI"));
}

#[tokio::test]
async fn signing_out_of_one_antigravity_folder_leaves_the_usual_sign_in() {
    let home = Home::new();
    home.client("agy", "");
    let slot = home.path().join("psyche/subscriptions/antigravity/work");
    fs::create_dir_all(&slot).unwrap();
    let own = home.path().join("own");
    let list = json!({"antigravity":[{"account":"antigravity"},
        {"account":"work","config_dir":slot},{"account":"own","config_dir":own}]});
    let accounts = home.with(Some(list));
    // The client asks for a pasted code, which has no place here.
    let said = accounts.act(&login("antigravity", Some("work"))).await;
    assert!(said.unwrap().contains("`psyche login antigravity 'work'`"));
    let said = accounts.act(&logout("antigravity", Some("work"))).await;
    assert!(said.unwrap().contains("Only the folder here was removed."));
    assert!(!slot.exists());
    let why = accounts.act(&logout("antigravity", Some("own"))).await;
    assert!(why.unwrap_err().contains("still signed in"));
    assert_eq!(home.calls(), "");
    let usual = logout("antigravity", Some("antigravity"));
    accounts.act(&usual).await.unwrap();
    assert!(home.calls().starts_with("logout in"));
}

#[tokio::test]
async fn a_held_sign_in_is_removed_and_the_one_of_codex_is_only_left() {
    let home = Home::new();
    let accounts = home.accounts();
    let held = |name: &str| {
        let settings = subscription::prepare(Provider::ChatGpt, Some(name), accounts.lookup());
        let (settings, _) = settings.map_err(|Failure(_, why)| why).unwrap();
        let sign_in = settings.sign_ins.iter().find(|s| s.account == name);
        let file = sign_in
            .unwrap()
            .directory
            .as_ref()
            .unwrap()
            .join("chatgpt.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "{}").unwrap();
        let known = subscription::finished(&settings, name, accounts.lookup());
        assert!(known.map_err(|Failure(_, why)| why).unwrap());
        file
    };
    let (first, second) = (held("a"), held("b"));
    let said = accounts.act(&logout("chatgpt", Some("a"))).await.unwrap();
    assert_eq!(said, "Signed out of chatgpt (account: a).");
    assert!(!first.exists() && second.exists());
    accounts.act(&logout("chatgpt", Some("b"))).await.unwrap();
    assert_eq!(home.saved(), json!({}));

    // Codex signs in by itself, and Psyche starts to follow it.
    let codex = home.path().join("user/.codex");
    fs::create_dir_all(&codex).unwrap();
    let tokens = json!({"auth_mode":"chatgpt","tokens":{"access_token":"a","account_id":"b"}});
    fs::write(codex.join("auth.json"), tokens.to_string()).unwrap();
    let why = accounts.act(&logout("chatgpt", None)).await.unwrap_err();
    assert!(why.contains("psyche logout codex"));
    held("c");
    let said = accounts
        .act(&logout("chatgpt", Some("chatgpt")))
        .await
        .unwrap();
    assert!(said.contains("Codex itself is still signed in"));
    assert!(codex.join("auth.json").exists());
    let saved = home.saved();
    assert_eq!(saved["chatgpt"]["accounts"], json!([{"account":"c"}]));
}

/// A sign-in server that approves the second time it is asked.
async fn xai() -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut asked = 0;
        while let Ok((mut stream, _)) = listener.accept().await {
            let (mut bytes, mut part) = (Vec::new(), [0; 4096]);
            let text = loop {
                let read = stream.read(&mut part).await.unwrap();
                bytes.extend_from_slice(&part[..read]);
                let text = String::from_utf8_lossy(&bytes).to_lowercase();
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "));
                if body.len() >= length.map_or(0, |n| n.parse().unwrap()) {
                    break text;
                }
            };
            let (status, body) = if text.starts_with("post /oauth2/device/code") {
                let page = "https://accounts.x.ai/device";
                let start = json!({"device_code":"secret-marker","user_code":"ABCD-1234",
                    "verification_uri":page,"expires_in":600,"interval":1});
                (200, start)
            } else {
                asked += 1;
                if asked == 1 {
                    (400, json!({"error":"authorization_pending"}))
                } else {
                    let tokens = json!({"access_token":"secret-marker-access","refresh_token":"secret-marker-renew",
                        "token_type":"Bearer","expires_in":3600});
                    (200, tokens)
                }
            };
            let body = body.to_string();
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    url
}

#[tokio::test]
async fn a_device_code_from_the_provider_ends_in_a_file_that_only_the_owner_reads() {
    let home = Home::new();
    let server = xai().await;
    let client = json!({"client_id":"test","issuer":server,"api":format!("{server}/v1")});
    let plain = home.accounts();
    let accounts = Accounts::reading(Arc::new(move |name| {
        if name == "PSYCHE_GROK_OAUTH" {
            return Ok(Some(client.to_string()));
        }
        (plain.lookup)(name)
    }));
    let said = accounts.act(&login("grok-direct", None)).await.unwrap();
    assert!(
        said.contains("https://accounts.x.ai/device") && said.contains("ABCD-1234"),
        "{said}"
    );
    let mut status = String::new();
    for _ in 0..400 {
        status = accounts.act(&Request::Status).await.unwrap();
        if status.contains("Sign-in to grok-direct (grok-direct): Signed in") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        status.contains("grok-direct | grok-direct | ready"),
        "{status}"
    );
    assert!(!said.contains("secret-marker") && !status.contains("secret-marker"));
    let another = accounts.act(&login("grok-direct", Some("work"))).await;
    // Another account needs no statement about its billing.
    assert!(another.unwrap().contains("ABCD-1234"));
    accounts.act(&logout("grok-direct", None)).await.unwrap();
    let status = accounts.act(&Request::Status).await.unwrap();
    assert!(
        status.contains("grok-direct | grok-direct | sign in again"),
        "{status}"
    );
    // Everything Psyche wrote is gone except its empty records.
    let left = std::process::Command::new("grep")
        .args(["-r", "secret-marker"])
        .arg(home.path())
        .output()
        .unwrap();
    assert!(left.stdout.is_empty());
}
