// SPDX-License-Identifier: AGPL-3.0-only
//! Signed addresses for one upload or download, good for an hour. An external store takes them itself. For the
//! built-in store the host serves [`Transfers::router`].
//!
//! Signing gives the right to the bytes, so ask the [`Catalog`](super::catalog::Catalog) first who holds them, and let
//! it record an upload once it is complete.
use super::{
    ADDRESS_LIFE, Bucket, BuiltIn, LargeFiles, LargeFilesError, Reading, Sha256, StoreError,
    TRANSFER_LIMIT, TakeError, chunks,
};
use axum::{
    Router,
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::StreamExt as _;
use hmac::{Hmac, KeyInit, Mac};
use std::io::{self, SeekFrom};
use std::ops::Range;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::fs::File;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use url::Url;
use uuid::Uuid;

/// How long a signed address is good for, in seconds.
pub const LIFE: u64 = ADDRESS_LIFE.as_secs();
const CONNECT: std::time::Duration = std::time::Duration::from_secs(10);

/// An object that a signed address is for.
#[derive(Clone, Copy, Debug)]
pub struct Object<'a> {
    pub bucket: Bucket,
    pub sha256: Sha256,
    pub size: u64,
    pub mime: &'a str,
}

/// A request that the holder of the address sends as it is.
#[derive(Clone, Debug)]
pub struct Signed {
    pub url: Url,
    pub headers: Vec<(&'static str, String)>,
}

pub struct Transfers {
    files: Arc<LargeFiles>,
    base: Url,
    key: [u8; 32],
}

#[derive(serde::Deserialize)]
struct Claim {
    size: u64,
    mime: String,
    until: u64,
    signature: String,
}

fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

impl Transfers {
    /// `base` is where the host mounts [`Self::router`]. Another `key` ends every address given out before.
    #[must_use]
    pub fn new(files: Arc<LargeFiles>, base: Url, key: [u8; 32]) -> Self {
        Self { files, base, key }
    }

    /// Addresses that end with this process. Ask [`Self::reached`] for their place.
    #[must_use]
    pub fn fresh(files: Arc<LargeFiles>) -> Self {
        let mut key = [0; 32];
        for half in key.chunks_mut(16) {
            half.copy_from_slice(Uuid::new_v4().as_bytes());
        }
        let base = Url::parse("http://localhost").expect("an address");
        Self::new(files, base, key)
    }

    /// The same signatures for a program that reached the host with these headers.
    /// Only it knows under which name and through which tunnel. `path` is where
    /// the host mounts [`Self::router`]. `None` without a usable `Host`.
    #[must_use]
    pub fn reached(&self, headers: &HeaderMap, path: &str) -> Option<Self> {
        let text = |name: &str| headers.get(name)?.to_str().ok();
        // A proxy that ends TLS says so.
        let scheme = match text("x-forwarded-proto") {
            Some("https") => "https",
            _ => "http",
        };
        let host = text("host")?;
        let mut base = Url::parse(&format!("{scheme}://{host}")).ok()?;
        let plain = base.username().is_empty() && base.path() == "/" && base.query().is_none();
        base.set_path(path);
        plain.then(|| Self {
            files: Arc::clone(&self.files),
            base,
            key: self.key,
        })
    }

    fn signature(&self, method: &str, object: &Object<'_>, until: u64) -> Hmac<sha2::Sha256> {
        let mut mac = Hmac::<sha2::Sha256>::new_from_slice(&self.key)
            .expect("HMAC takes a key of any length");
        let (folder, sha256, size) = (object.bucket.folder(), object.sha256, object.size);
        let text = format!(
            "{method}\n{folder}\n{sha256}\n{size}\n{until}\n{}",
            object.mime
        );
        mac.update(text.as_bytes());
        mac
    }

    fn sign(&self, method: &str, object: &Object<'_>, until: u64) -> Url {
        let signature = self
            .signature(method, object, until)
            .finalize()
            .into_bytes();
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("an HTTP address has a path")
            .pop_if_empty()
            .extend([object.bucket.folder(), &object.sha256.to_string()]);
        url.query_pairs_mut()
            .append_pair("size", &object.size.to_string())
            .append_pair("mime", object.mime)
            .append_pair("until", &until.to_string())
            .append_pair("signature", &URL_SAFE_NO_PAD.encode(signature));
        url
    }

    /// Where to read this object for the next hour, whole or in ranges.
    #[must_use]
    pub fn download(&self, object: &Object<'_>) -> Signed {
        let url = self.files.download(object.bucket, &object.sha256);
        Signed {
            url: url.unwrap_or_else(|| self.sign("GET", object, now() + LIFE)),
            headers: Vec::new(),
        }
    }

    /// Where to send this object within the next hour, in one `PUT`.
    #[must_use]
    pub fn upload(&self, object: &Object<'_>) -> Signed {
        let external = self
            .files
            .upload(object.bucket, &object.sha256, object.mime);
        match external {
            Some(upload) => Signed {
                url: upload.url,
                headers: upload.headers.into(),
            },
            None => Signed {
                url: self.sign("PUT", object, now() + LIFE),
                headers: vec![("content-type", object.mime.to_owned())],
            },
        }
    }

    /// The routes of the built-in store. Without a signature they answer nothing.
    pub fn router(self: Arc<Self>) -> Router {
        Router::new()
            .route("/{bucket}/{sha256}", get(read_out).put(receive))
            .with_state(self)
    }

    /// The object of a request, if its address is signed for `method` and not too old.
    fn check<'a>(
        &self,
        method: &str,
        (bucket, sha256): &(String, String),
        claim: &'a Claim,
    ) -> Result<(Object<'a>, &BuiltIn), StatusCode> {
        let object = Object {
            bucket: Bucket::of_folder(bucket).ok_or(StatusCode::NOT_FOUND)?,
            sha256: sha256.parse().map_err(|_| StatusCode::NOT_FOUND)?,
            size: claim.size,
            mime: &claim.mime,
        };
        let signature = URL_SAFE_NO_PAD.decode(&claim.signature);
        let signature = signature.map_err(|_| StatusCode::FORBIDDEN)?;
        let expected = self.signature(method, &object, claim.until);
        if expected.verify_slice(&signature).is_err() || now() > claim.until {
            return Err(StatusCode::FORBIDDEN);
        }
        let store = self.files.streamed().ok_or(StatusCode::NOT_FOUND)?;
        Ok((object, store))
    }
}

/// A client for `address`, which can be a tunnel on this computer.
pub(crate) fn client(address: &Url) -> reqwest::ClientBuilder {
    let http = crate::http_client::builder()
        .connect_timeout(CONNECT)
        .timeout(TRANSFER_LIMIT);
    let here = match address.host() {
        Some(url::Host::Ipv4(at)) => at.is_loopback(),
        Some(url::Host::Ipv6(at)) => at.is_loopback(),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => false,
    };
    // A proxy for the web cannot reach this computer.
    if here { http.no_proxy() } else { http }
}

/// Send a file to a signed address, with the headers that came with it.
///
/// # Errors
/// The store did not take the file.
pub async fn send(
    address: Url,
    headers: impl IntoIterator<Item = (String, String)>,
    file: File,
    size: u64,
) -> Result<(), LargeFilesError> {
    let http = client(&address).build()?;
    let mut request = http
        .put(address)
        .header(header::CONTENT_LENGTH, size)
        .body(reqwest::Body::wrap_stream(chunks(file)));
    for (name, value) in headers {
        request = request.header(name, value);
    }
    match request.send().await?.status() {
        status if status.is_success() => Ok(()),
        status => Err(LargeFilesError::Status(status)),
    }
}

/// Read an object from a signed address, checked as [`LargeFiles::open`] does.
///
/// # Errors
/// Nothing answers there, or not with an object of this size.
pub async fn open(address: Url, sha256: &Sha256, size: u64) -> Result<Reading, StoreError> {
    let http = client(&address).build().map_err(LargeFilesError::from)?;
    let answer = http.get(address).send().await;
    let answer = answer.map_err(LargeFilesError::from)?;
    match answer.status() {
        StatusCode::OK if answer.content_length().is_some_and(|len| len != size) => {
            Err(StoreError::Differs(*sha256))
        }
        StatusCode::OK => {
            let bytes = answer.bytes_stream();
            let bytes = bytes.map(|chunk| chunk.map(Into::into).map_err(io::Error::other));
            Ok(Reading::new(bytes.boxed(), *sha256, size))
        }
        StatusCode::NOT_FOUND => Err(StoreError::Missing(*sha256)),
        status => Err(LargeFilesError::Status(status).into()),
    }
}

/// The part that a `Range` asks for. `None` stands for the whole object, also for a form that this does not serve,
/// which HTTP allows. An error is a range outside the object.
fn range(header: &str, size: u64) -> Result<Option<Range<u64>>, ()> {
    let Some((first, last)) = header
        .strip_prefix("bytes=")
        .filter(|ranges| !ranges.contains(','))
        .and_then(|range| range.trim().split_once('-'))
    else {
        return Ok(None);
    };
    let range = match (first.parse::<u64>(), last.parse::<u64>()) {
        (Ok(first), Ok(last)) if last < first => return Ok(None),
        (Ok(first), Ok(last)) => first..last.saturating_add(1).min(size),
        (Ok(first), Err(_)) if last.is_empty() => first..size,
        (Err(_), Ok(last)) if first.is_empty() => size.saturating_sub(last)..size,
        _ => return Ok(None),
    };
    if range.is_empty() {
        return Err(());
    }
    Ok(Some(range))
}

/// What a browser may do with a file that someone sent: show it, and run nothing in it.
fn guarded(object: &Object<'_>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let mut set = |name: HeaderName, value: HeaderValue| headers.insert(name, value);
    let mime = HeaderValue::from_str(object.mime);
    let unknown = HeaderValue::from_static("application/octet-stream");
    set(
        header::CONTENT_TYPE,
        mime.ok().filter(|m| !m.is_empty()).unwrap_or(unknown),
    );
    set(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    set(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    set(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    set(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=3600, immutable"),
    );
    if let Ok(tag) = HeaderValue::from_str(&format!("\"{}\"", object.sha256)) {
        set(header::ETAG, tag);
    }
    headers
}

async fn read_out(
    State(transfers): State<Arc<Transfers>>,
    method: Method,
    Path(path): Path<(String, String)>,
    Query(claim): Query<Claim>,
    asked: HeaderMap,
) -> Result<Response, StatusCode> {
    let (object, store) = transfers.check("GET", &path, &claim)?;
    let found = store.open(object.bucket, &object.sha256).await;
    let (mut file, kept) = found
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::NOT_FOUND)?;
    if kept != object.size {
        // Damaged. Better no answer than a wrong one.
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let mut headers = guarded(&object);
    // `If-Range` keeps the parts of one download to one version.
    let same = asked
        .get(header::IF_RANGE)
        .is_none_or(|tag| headers.get(header::ETAG) == Some(tag));
    let wanted = asked
        .get(header::RANGE)
        .filter(|_| same)
        .and_then(|value| value.to_str().ok());
    let size = object.size;
    let part = match wanted.map_or(Ok(None), |value| range(value, size)) {
        Ok(part) => part,
        Err(()) => {
            let length = HeaderValue::from_str(&format!("bytes */{size}"));
            headers.insert(header::CONTENT_RANGE, length.expect("digits"));
            return Ok((StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response());
        }
    };
    let length = part.as_ref().map_or(size, |part| part.end - part.start);
    headers.insert(header::CONTENT_LENGTH, length.into());
    let head = method == Method::HEAD;
    let Some(part) = part else {
        let body = if head {
            Body::empty()
        } else {
            // A wrong hash ends the connection before the last piece.
            Body::from_stream(Reading::new(chunks(file), object.sha256, size).into_stream())
        };
        return Ok((headers, body).into_response());
    };
    let place = format!("bytes {}-{}/{size}", part.start, part.end - 1);
    headers.insert(
        header::CONTENT_RANGE,
        HeaderValue::from_str(&place).expect("digits"),
    );
    let body = if head {
        Body::empty()
    } else {
        // A part shows no damage by itself, and its reader cannot check it.
        let whole = store.is_whole(object.bucket, &object.sha256, size, &mut file);
        if !whole.await.unwrap_or(false) {
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
        Body::from_stream(slice(file, part).await?)
    };
    Ok((StatusCode::PARTIAL_CONTENT, headers, body).into_response())
}

async fn slice(
    mut file: File,
    part: Range<u64>,
) -> Result<impl futures_util::Stream<Item = std::io::Result<Vec<u8>>>, StatusCode> {
    file.seek(SeekFrom::Start(part.start))
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let left = part.end - part.start;
    Ok(futures_util::stream::try_unfold(
        (file, left),
        |(mut file, left)| async move {
            if left == 0 {
                return Ok(None);
            }
            let most = usize::try_from(left).map_or(super::CHUNK, |left| left.min(super::CHUNK));
            let mut chunk = vec![0; most];
            let read = file.read(&mut chunk).await?;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            chunk.truncate(read);
            Ok(Some((chunk, (file, left - read as u64))))
        },
    ))
}

async fn receive(
    State(transfers): State<Arc<Transfers>>,
    Path(path): Path<(String, String)>,
    Query(claim): Query<Claim>,
    body: Body,
) -> Result<StatusCode, StatusCode> {
    let (object, store) = transfers.check("PUT", &path, &claim)?;
    let mut bytes = body.into_data_stream();
    let taken = store
        .take(object.bucket, &object.sha256, object.size, &mut bytes)
        .await;
    match taken {
        Ok(()) => Ok(StatusCode::CREATED),
        Err(TakeError::Interrupted) => Err(StatusCode::BAD_REQUEST),
        Err(TakeError::Differs | TakeError::TooLarge) => Err(StatusCode::UNPROCESSABLE_ENTITY),
        Err(TakeError::Folder(_) | TakeError::Store(_)) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_ends_after_its_hour_and_with_another_key() {
        let files = Arc::new(LargeFiles::built_in("unused".into()));
        let base: Url = "http://127.0.0.1/large".parse().unwrap();
        let transfers = Transfers::new(Arc::clone(&files), base.clone(), [1; 32]);
        let (other, mime) = (Transfers::new(files, base, [2; 32]), "video/mp4");
        let object = Object {
            bucket: Bucket::Files,
            sha256: Sha256([7; 32]),
            size: 5,
            mime,
        };
        let path = ("files".to_owned(), object.sha256.to_string());
        let checked = |transfers: &Transfers, until: u64| {
            let url = transfers.sign("GET", &object, until);
            let value = url.query_pairs().find(|(name, _)| name == "signature");
            let claim = Claim {
                size: 5,
                mime: mime.into(),
                until,
                signature: value.unwrap().1.into_owned(),
            };
            let found = other.check("GET", &path, &claim);
            found.map(|(object, _)| object.size)
        };
        assert_eq!(checked(&other, now() + 60), Ok(5));
        assert_eq!(checked(&other, now() - 1), Err(StatusCode::FORBIDDEN));
        assert_eq!(checked(&transfers, now() + 60), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn an_address_leads_back_the_way_the_request_came() {
        let transfers = Transfers::fresh(Arc::new(LargeFiles::built_in("unused".into())));
        let object = Object {
            bucket: Bucket::Files,
            sha256: Sha256([7; 32]),
            size: 5,
            mime: "",
        };
        let reached = |host: &str, scheme: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert("host", host.parse().unwrap());
            if let Some(scheme) = scheme {
                headers.insert("x-forwarded-proto", scheme.parse().unwrap());
            }
            let found = transfers.reached(&headers, "/large")?;
            let url = found.download(&object).url;
            Some(url[..url::Position::AfterPath].replace(&object.sha256.to_string(), "X"))
        };
        for (host, scheme, at) in [
            ("127.0.0.1:7435", None, "http://127.0.0.1:7435"),
            ("[::1]:7435", Some("http"), "http://[::1]:7435"),
            ("files.example", Some("https"), "https://files.example"),
        ] {
            assert_eq!(reached(host, scheme), Some(format!("{at}/large/files/X")));
        }
        for host in ["", "a b", "me@files.example", "files.example/x"] {
            assert_eq!(reached(host, None), None, "{host}");
        }
        assert!(transfers.reached(&HeaderMap::new(), "/large").is_none());
    }

    #[test]
    fn a_range_is_served_refused_or_left_for_the_whole() {
        for (header, size, expected) in [
            ("bytes=0-0", 10, Ok(Some(0..1))),
            ("bytes=3-", 10, Ok(Some(3..10))),
            ("bytes=3-99", 10, Ok(Some(3..10))),
            ("bytes=-4", 10, Ok(Some(6..10))),
            ("bytes=-99", 10, Ok(Some(0..10))),
            ("bytes=10-", 10, Err(())),
            ("bytes=-0", 10, Err(())),
            ("bytes=0-", 0, Err(())),
            ("bytes=5-3", 10, Ok(None)),
            ("bytes=0-1,3-4", 10, Ok(None)),
            ("bytes=x-3", 10, Ok(None)),
            ("lines=0-3", 10, Ok(None)),
            ("bytes=0-18446744073709551615", 10, Ok(Some(0..10))),
        ] {
            assert_eq!(range(header, size), expected, "{header}");
        }
    }
}
