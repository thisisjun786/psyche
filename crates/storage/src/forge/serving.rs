// SPDX-License-Identifier: AGPL-3.0-only
//! The network side: Git's smart HTTP protocol, files with their versions and
//! [`Ask`]. Mount the router where the installation already listens.
//!
//! - `/git/{repository}.git`: what `git clone`, `fetch` and `push` speak
//! - `/forge/files/{repository}/{path}`: `GET`, `PUT` and `DELETE` with `ETag`
//! - `POST /forge/ask`: any [`Ask`] as JSON
//! - `/git/{repository}.git/info/lfs`: where the files behind pointers are, if the
//!   server keeps [large files](super::Forge::with_large_files). Their bytes are at
//!   signed addresses under `/large-files`.
//!
//! A pass is the password of Git, under any name, or a bearer token.
#![expect(
    clippy::result_large_err,
    reason = "a refusal is the answer itself, made once for a request"
)]
use super::{
    Ask, Caller, ForgeError, Service,
    area::{aside, branch_name, tip},
    command, git, invalid, lfs, output,
};
use crate::{large_files::transfer::Transfers, recovery::Scratch};
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::Engine as _;
use flate2::read::GzDecoder;
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use std::{io::Read, pin::Pin, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::timeout,
};

/// Another way to know a word, such as the pass of a job that a hub gave out.
pub type Admit =
    Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Option<Caller>> + Send>> + Send + Sync>;

/// A fetch names the commits it wants and has. Git's own server stops here too.
const FETCH: usize = 10 * 1024 * 1024;
/// A single file through the plain routes. Git takes larger ones.
const FILE: usize = super::files::MOST as usize;
/// The orders of a push come before its pack, and there is one.
const ORDERS: usize = 16 * 1024;
/// A push of which nothing more comes for this long is given up.
const STALL: Duration = Duration::from_secs(60);
const CHUNK: usize = 64 * 1024;

#[derive(Clone)]
pub(super) struct App {
    pub(super) service: Service,
    admit: Option<Admit>,
    pub(super) transfers: Option<Arc<Transfers>>,
}

/// `admit` is asked about words that are no pass of the database.
pub fn router(service: Service, admit: Option<Admit>) -> Router {
    let transfers = service.forge.large.as_ref().map(lfs::transfers);
    let mut app = Router::new()
        .route("/git/{repo}/info/refs", get(refs))
        .route("/git/{repo}/git-upload-pack", post(fetch))
        .route("/git/{repo}/git-receive-pack", post(push))
        .route(
            "/forge/files/{repo}/{*path}",
            get(read).put(write).delete(delete),
        )
        .route("/forge/ask", post(ask));
    if transfers.is_some() {
        app = app.route("/git/{repo}/info/lfs/objects/batch", post(lfs::batch));
    }
    let app = app.layer(DefaultBodyLimit::max(FILE)).with_state(App {
        service,
        admit,
        transfers: transfers.clone(),
    });
    match transfers {
        // A signature stands for the pass here, and the store limits the size.
        Some(transfers) => app.nest(lfs::SIGNED, transfers.router()),
        None => app,
    }
}

impl IntoResponse for ForgeError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::Missing(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::Store(crate::recovery::Error::Busy) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Store(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = Json(serde_json::json!({ "error": self.to_string() }));
        (status, body).into_response()
    }
}

/// Git asks for a password when it reads this.
fn stranger() -> Response {
    let ask = [(header::WWW_AUTHENTICATE, "Basic realm=\"Psyche\"")];
    (StatusCode::UNAUTHORIZED, ask, "a pass is needed\n").into_response()
}

fn word(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, rest) = value.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") {
        return Some(rest.trim().to_owned());
    }
    let basic = scheme.eq_ignore_ascii_case("basic").then_some(rest)?;
    let bytes = base64::engine::general_purpose::STANDARD;
    let pair = String::from_utf8(bytes.decode(basic.trim()).ok()?).ok()?;
    Some(pair.split_once(':')?.1.to_owned())
}

impl App {
    async fn caller(&self, headers: &HeaderMap) -> Result<Caller, Response> {
        let word = word(headers).ok_or_else(stranger)?;
        let known = async {
            let db = self.service.connect().await?;
            self.service.forge.admitted(&db, &word).await
        };
        if let Some(caller) = known.await.map_err(IntoResponse::into_response)? {
            return Ok(caller);
        }
        let other = match &self.admit {
            Some(admit) => admit(word).await,
            None => None,
        };
        other.ok_or_else(stranger)
    }

    pub(super) async fn reader(
        &self,
        headers: &HeaderMap,
        repo: &str,
    ) -> Result<(Caller, String), Response> {
        let caller = self.caller(headers).await?;
        let repo = repo.strip_suffix(".git").unwrap_or(repo).to_owned();
        caller.may_see(&repo).map_err(IntoResponse::into_response)?;
        Ok((caller, repo))
    }
}

#[derive(Deserialize)]
struct Wanted {
    service: Option<String>,
}

/// Git's second protocol, when the client speaks it.
fn protocol(headers: &HeaderMap) -> Option<&'static str> {
    let asked = headers.get("git-protocol")?.to_str().ok()?;
    asked
        .split(':')
        .any(|part| part == "version=2")
        .then_some("version=2")
}

fn answer(service: &str, kind: &str, body: Body) -> Response {
    let kind = format!("application/x-git-{service}-{kind}");
    let mut response = body.into_response();
    let headers = response.headers_mut();
    if let Ok(kind) = HeaderValue::from_str(&kind) {
        headers.insert(header::CONTENT_TYPE, kind);
    }
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

async fn refs(
    State(app): State<App>,
    Path(repo): Path<String>,
    Query(wanted): Query<Wanted>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, repo) = app.reader(&headers, &repo).await?;
    let service = match wanted.service.as_deref() {
        Some("git-upload-pack") => "upload-pack",
        Some("git-receive-pack") => "receive-pack",
        _ => {
            let why = "this server only speaks the smart protocol of Git";
            return Err(ForgeError::Invalid(why.into()).into_response());
        }
    };
    let protocol = (service == "upload-pack")
        .then(|| protocol(&headers))
        .flatten();
    let listed = async {
        let db = app.service.connect().await?;
        let area = app.service.forge.area(&db, &repo).await?;
        let mut ask = command(&area.dir);
        if let Some(protocol) = protocol {
            ask.env("GIT_PROTOCOL", protocol);
        }
        ask.args([service, "--stateless-rpc", "--advertise-refs", "."]);
        aside(move || Ok(output(ask, b"")?)).await
    };
    let listed = listed.await.map_err(IntoResponse::into_response)?;
    let line = format!("# service=git-{service}\n");
    let mut body = format!("{:04x}{line}0000", line.len() + 4).into_bytes();
    body.extend(listed);
    Ok(answer(service, "advertisement", body.into()))
}

async fn fetch(
    State(app): State<App>,
    Path(repo): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (parts, body) = request.into_parts();
    let (_, repo) = app.reader(&parts.headers, &repo).await?;
    let unreadable = || ForgeError::Invalid("the request does not parse".into()).into_response();
    let body = to_bytes(body, FETCH).await.map_err(|_| unreadable())?;
    let packed = parts.headers.get(header::CONTENT_ENCODING);
    let body = if packed.is_some_and(|kind| kind == "gzip") {
        let mut plain = Vec::new();
        let mut reader = GzDecoder::new(&body[..]).take(FETCH as u64);
        reader.read_to_end(&mut plain).map_err(|_| unreadable())?;
        plain.into()
    } else {
        body
    };
    let sent = send(&app, &repo, protocol(&parts.headers), body).await;
    sent.map_err(IntoResponse::into_response)
}

async fn send(
    app: &App,
    repo: &str,
    protocol: Option<&str>,
    request: Bytes,
) -> Result<Response, ForgeError> {
    let db = app.service.connect().await?;
    let area = app.service.forge.area(&db, repo).await?;
    let mut ask = command(&area.dir);
    if let Some(protocol) = protocol {
        ask.env("GIT_PROTOCOL", protocol);
    }
    // The branches can have moved since the client saw them.
    ask.args(["-c", "uploadpack.allowAnySHA1InWant=true", "upload-pack"]);
    ask.args(["--stateless-rpc", "--timeout=60", "."]);
    let mut child = tokio::process::Command::from(ask)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().ok_or_else(invalid)?;
    let out = child.stdout.take().ok_or_else(invalid)?;
    // Beside the reading, so that neither pipe fills while the other waits.
    tokio::spawn(async move { input.write_all(&request).await });
    let body = stream::try_unfold((child, out), |(mut child, mut out)| async move {
        let mut chunk = Vec::with_capacity(CHUNK);
        if out.read_buf(&mut chunk).await? > 0 {
            return Ok(Some((chunk, (child, out))));
        }
        // An answer that was cut short must not read as a whole one.
        match child.wait().await?.success() {
            true => Ok(None),
            false => Err(std::io::Error::other("git upload-pack failed")),
        }
    });
    Ok(answer("upload-pack", "result", Body::from_stream(body)))
}

/// The one thing a push does.
#[derive(Debug, PartialEq, Eq)]
enum Move {
    Branch(String),
    Tag(String),
}

/// Whether the orders that `request` begins with are all there, or never will be.
fn complete(request: &[u8]) -> bool {
    let mut at = 0;
    while let Some(length) = request.get(at..at + 4) {
        let length = std::str::from_utf8(length).ok();
        match length.and_then(|length| usize::from_str_radix(length, 16).ok()) {
            Some(length @ 4..) => at += length,
            _ => return true,
        }
    }
    request.len() >= ORDERS
}

/// What a push wants to move. `None` for the empty one that Git sends to ask
/// whether a large one would be taken.
fn moves(request: &[u8]) -> Result<Option<Move>, ForgeError> {
    let refuse = |why: &str| ForgeError::Invalid(why.into());
    let cut = || refuse("the push does not parse");
    let mut orders = Vec::new();
    let mut rest = request;
    loop {
        let (length, after) = rest.split_at_checked(4).ok_or_else(cut)?;
        let length = std::str::from_utf8(length).map_err(|_| cut())?;
        let length = usize::from_str_radix(length, 16).map_err(|_| cut())?;
        if length == 0 {
            rest = after;
            break;
        }
        let length = length.checked_sub(4).ok_or_else(cut)?;
        let (order, after) = after.split_at_checked(length).ok_or_else(cut)?;
        orders.push(order);
        rest = after;
    }
    let order = match orders[..] {
        [] if rest.is_empty() => return Ok(None),
        [order] => order,
        _ => return Err(refuse("push one branch at a time")),
    };
    let order = order.split(|&b| b == 0 || b == b'\n').next();
    let order = std::str::from_utf8(order.unwrap_or_default()).map_err(|_| cut())?;
    let fields: Vec<_> = order.splitn(3, ' ').collect();
    let [old, new, name] = fields[..] else {
        return Err(cut());
    };
    let none = |id: &str| id.bytes().all(|b| b == b'0');
    if none(new) {
        return Err(refuse("a push deletes nothing here"));
    }
    if let Some(branch) = name.strip_prefix("refs/heads/") {
        branch_name(branch)?;
        return Ok(Some(Move::Branch(branch.to_owned())));
    }
    match name.strip_prefix("refs/tags/") {
        Some(tag) if none(old) => {
            branch_name(tag)?;
            Ok(Some(Move::Tag(tag.to_owned())))
        }
        Some(_) => Err(refuse("a tag stays where it is")),
        None => Err(refuse("only branches and tags can be pushed")),
    }
}

async fn push(
    State(app): State<App>,
    Path(repo): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (parts, body) = request.into_parts();
    let (caller, repo) = app.reader(&parts.headers, &repo).await?;
    let taken = take(&app, &caller, &repo, body).await;
    let said = taken.map_err(IntoResponse::into_response)?;
    Ok(answer("receive-pack", "result", said.into()))
}

/// Read a push to its end before a repository waits for it, then let Git judge
/// it in a successor. A refused one leaves nothing.
async fn take(app: &App, caller: &Caller, repo: &str, body: Body) -> Result<Vec<u8>, ForgeError> {
    let broken = || ForgeError::Invalid("the push stopped before its end".into());
    let mut body = body.into_data_stream();
    let mut next = async || match timeout(STALL, body.next()).await {
        Ok(chunk) => chunk.transpose().map_err(|_| broken()),
        Err(_) => Err(broken()),
    };
    let mut begun = Vec::new();
    while !complete(&begun) {
        match next().await? {
            Some(chunk) => begun.extend_from_slice(&chunk),
            None => break,
        }
    }
    let forge = &app.service.forge;
    let mut db = app.service.connect().await?;
    let about = forge.repository(&db, repo).await?;
    // Only an order that is complete says whether it may.
    let order = moves(&begun)?;
    match &order {
        Some(Move::Branch(branch)) => caller.may_move(&about, branch)?,
        Some(Move::Tag(_)) => caller.may_decide(repo)?,
        None => {}
    }
    let scratch: Scratch = forge.scratch()?;
    let held = scratch.0.join("push");
    let mut file = tokio::fs::File::create_new(&held).await?;
    file.write_all(&begun).await?;
    while let Some(chunk) = next().await? {
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    drop(file);
    let Some(order) = order else {
        return Ok(Vec::new());
    };
    let tx = db.transaction().await?;
    let (area, next) = forge.change(&tx, repo).await?;
    let mut receive = command(&next.dir);
    receive.args([
        "-c",
        "receive.denyNonFastForwards=true",
        "-c",
        "receive.denyDeletes=true",
        "-c",
        "receive.denyCurrentBranch=ignore",
        // One pack, whatever it holds.
        "-c",
        "receive.unpackLimit=1",
        "-c",
        "receive.autogc=false",
        "receive-pack",
        "--stateless-rpc",
        ".",
    ]);
    let said = aside(move || {
        let done = receive
            .stdin(std::fs::File::open(held)?)
            .stderr(Stdio::null())
            .output()?;
        match done.status.success() {
            true => Ok(done.stdout),
            false => Err(ForgeError::Invalid("Git refused the push".into())),
        }
    })
    .await?;
    let moved = match &order {
        Move::Branch(branch) => tip(&area.dir, branch) != tip(&next.dir, branch),
        Move::Tag(tag) => {
            let name = format!("refs/tags/{tag}");
            git(&next.dir, &["show-ref", "--verify", &name], b"").is_ok()
        }
    };
    if moved {
        if let Move::Branch(branch) = &order
            && let Some(commit) = tip(&next.dir, branch)
        {
            forge
                .pushed(&tx, caller, (&area, &next.dir), &commit)
                .await?;
        }
        forge.land(tx, &area, next).await?;
    }
    Ok(said)
}

async fn ask(
    State(app): State<App>,
    headers: HeaderMap,
    Json(ask): Json<Ask>,
) -> Result<Response, Response> {
    let caller = app.caller(&headers).await?;
    let done = app.service.ask(&caller, ask).await;
    let value = done.map_err(IntoResponse::into_response)?;
    Ok(Json(value).into_response())
}

#[derive(Deserialize)]
struct Place {
    /// A branch or a commit to read from, or the branch to write to.
    at: Option<String>,
    message: Option<String>,
}

fn tagged(status: StatusCode, version: Option<&str>, commit: &str, body: Body) -> Response {
    let mut response = (status, body).into_response();
    let quoted = version.and_then(|version| HeaderValue::try_from(format!("\"{version}\"")).ok());
    if let Some(quoted) = quoted {
        response.headers_mut().insert(header::ETAG, quoted);
    }
    if let Ok(commit) = HeaderValue::from_str(commit) {
        response.headers_mut().insert("psyche-commit", commit);
    }
    response
}

async fn read(
    State(app): State<App>,
    Path((repo, path)): Path<(String, String)>,
    Query(place): Query<Place>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, repo) = app.reader(&headers, &repo).await?;
    let found = async {
        let mut db = app.service.connect().await?;
        let at = place.at.as_deref();
        app.service.forge.read(&mut db, &repo, &path, at).await
    };
    let found = found.await.map_err(IntoResponse::into_response)?;
    let same = headers.get(header::IF_NONE_MATCH).and_then(tag);
    let (status, body) = match same.as_deref() == Some(&found.version) {
        true => (StatusCode::NOT_MODIFIED, Body::empty()),
        false => (StatusCode::OK, found.bytes.into()),
    };
    Ok(tagged(status, Some(&found.version), &found.commit, body))
}

fn tag(value: &HeaderValue) -> Option<String> {
    let value = value.to_str().ok()?.trim();
    let value = value.strip_prefix("W/").unwrap_or(value);
    Some(value.trim_matches('"').to_owned())
}

/// The version the writer has read. `If-None-Match: *` says that there was none.
fn expected(headers: &HeaderMap) -> Result<Option<String>, Response> {
    if let Some(version) = headers.get(header::IF_MATCH).and_then(tag) {
        return Ok(Some(version));
    }
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|value| value == "*")
    {
        return Ok(None);
    }
    let why = "send If-Match with the version you read, or If-None-Match: * for a new file";
    Err((StatusCode::PRECONDITION_REQUIRED, why).into_response())
}

async fn save(
    app: App,
    (repo, path): (String, String),
    place: Place,
    headers: HeaderMap,
    bytes: Option<Bytes>,
) -> Result<Response, Response> {
    let (caller, repo) = app.reader(&headers, &repo).await?;
    let expected = expected(&headers)?;
    let saved = async {
        let mut db = app.service.connect().await?;
        let (branch, message) = (place.at.as_deref(), place.message.as_deref());
        let (bytes, expected) = (bytes.as_deref(), expected.as_deref());
        let forge = &app.service.forge;
        forge
            .write(
                &mut db, &caller, &repo, branch, &path, bytes, expected, message,
            )
            .await
    };
    match saved.await {
        Ok((version, commit)) => Ok(tagged(
            StatusCode::OK,
            version.as_deref(),
            &commit,
            Body::empty(),
        )),
        // The header that the writer sent does not hold any more.
        Err(ForgeError::Conflict(why)) => {
            Err((StatusCode::PRECONDITION_FAILED, format!("{why}\n")).into_response())
        }
        Err(error) => Err(error.into_response()),
    }
}

async fn write(
    State(app): State<App>,
    Path(file): Path<(String, String)>,
    Query(place): Query<Place>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, Response> {
    save(app, file, place, headers, Some(bytes)).await
}

async fn delete(
    State(app): State<App>,
    Path(file): Path<(String, String)>,
    Query(place): Query<Place>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    save(app, file, place, headers, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "0000000000000000000000000000000000000000";
    const NEW: &str = "0123456789abcdef0123456789abcdef01234567";

    fn order(old: &str, new: &str, name: &str) -> String {
        let text = format!("{old} {new} {name}\0 report-status\n");
        format!("{:04x}{text}", text.len() + 4)
    }

    #[test]
    fn a_push_moves_one_branch_or_makes_one_tag() {
        let taken = |request: &str| moves(request.as_bytes());
        let push = order(OLD, NEW, "refs/heads/feature/one");
        let branch = Move::Branch("feature/one".into());
        assert_eq!(taken(&format!("{push}0000PACK")).unwrap(), Some(branch));
        let tag = order(OLD, NEW, "refs/tags/v1");
        let made = Some(Move::Tag("v1".into()));
        assert_eq!(taken(&format!("{tag}0000PACK")).unwrap(), made);
        assert_eq!(taken("0000").unwrap(), None);
        for refused in [
            format!("{push}{}0000PACK", order(OLD, NEW, "refs/heads/main")),
            format!("{}0000PACK", order(NEW, OLD, "refs/heads/main")),
            format!("{}0000PACK", order(NEW, NEW, "refs/tags/v1")),
            format!("{}0000PACK", order(OLD, NEW, "refs/heads/../heads/main")),
            format!("{}0000PACK", order(OLD, NEW, "HEAD")),
            push.clone(),
            push[..20].to_owned(),
            "0003".to_owned(),
            "0000PACK".to_owned(),
            String::new(),
        ] {
            assert!(taken(&refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_pass_comes_as_a_bearer_or_as_the_password_of_git() {
        let said = |value: &'static str| {
            let value = HeaderValue::from_static(value);
            word(&HeaderMap::from_iter([(header::AUTHORIZATION, value)]))
        };
        assert_eq!(said("Bearer abc").as_deref(), Some("abc"));
        // `git:a:b`, whose password is `a:b`.
        assert_eq!(said("Basic Z2l0OmE6Yg==").as_deref(), Some("a:b"));
        assert_eq!(said("Digest abc"), None);
    }
}
