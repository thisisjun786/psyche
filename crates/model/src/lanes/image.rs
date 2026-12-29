// SPDX-License-Identifier: AGPL-3.0-only
//! Pictures from a provider. A lost answer never causes a second purchase: the
//! request stays open under its ticket until its result is known.
mod flux;
mod gemini;
mod openai;

use super::{Attempt, Fault, Lost, Reply, Route, fault, fetch, refused_unbilled};
use psyche_outlets::{
    BoxFuture, Cancel,
    capability::{
        Capability, InvalidRoute, Lane, Output, RouteKey, Subject, Trial, Trouble, digest,
    },
    image::{ImageError, ImageRequest, ImageResult, Images, Job, JobError, Jobs, Picture, Ticket},
    receipt::Outcome,
};
use reqwest::{RequestBuilder, Url};
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, sleep, timeout_at};

/// Sixteen large pictures as text.
const MAX_BODY: usize = 256 << 20;
const MAX_NOTE: usize = 1 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ImageProtocol {
    /// OpenAI's Images API, which answers with the pictures.
    OpenAi,
    /// Black Forest Labs, which accepts a job and is asked about it later.
    Flux,
    /// Gemini's Interactions API, which answers with the picture.
    Gemini,
}

impl ImageProtocol {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai-images",
            Self::Flux => "bfl-flux",
            Self::Gemini => "gemini-interactions",
        }
    }
}

/// An image model behind an API.
#[derive(Clone)]
pub struct ImageGateway {
    route: Route,
    protocol: ImageProtocol,
    jobs: Arc<dyn Jobs>,
    pause: Duration,
}

/// What one request looks like for a provider.
struct Call {
    path: String,
    body: Value,
}

type Encoded = Result<Call, ImageError>;

/// What an answer to a request holds.
enum Made {
    /// The sound pictures and the quality that the provider reports.
    Pictures(Vec<Picture>, Option<String>),
    /// The provider finished without a picture.
    Nothing,
    /// Not the provider's own answer, or no picture in it can be read. The
    /// purchase may stand.
    Unclear,
}

impl Made {
    /// One damaged picture does not cost the others.
    fn of(files: Vec<Option<Picture>>, quality: Option<String>) -> Self {
        if files.is_empty() {
            return Self::Nothing;
        }
        let sound: Vec<_> = files.into_iter().flatten().collect();
        if sound.is_empty() {
            Self::Unclear
        } else {
            Self::Pictures(sound, quality)
        }
    }
}

const fn unsupported(why: &'static str) -> ImageError {
    ImageError::Unsupported(why)
}

fn failure(fault: Fault) -> ImageError {
    match fault {
        Fault::Invalid(why) => ImageError::Invalid(why),
        Fault::Unproven(refusal) => ImageError::Unproven(refusal),
        Fault::Deferred(stop) => ImageError::Deferred(stop),
        Fault::Protected => ImageError::Protected,
        Fault::Cancelled => ImageError::Cancelled,
        Fault::Access => ImageError::Access,
        Fault::Rejected => ImageError::Rejected,
        Fault::Later => ImageError::Later { after_ms: None },
        Fault::WrongModel | Fault::Broken => ImageError::Failed,
    }
}

fn storage(error: JobError) -> ImageError {
    match error {
        JobError::Open(ticket) => ImageError::Open(ticket),
        JobError::Unknown => ImageError::Invalid("This image request is not open"),
        JobError::Storage => ImageError::Storage,
    }
}

/// Whether the content rules caused a refusal.
fn moderated(body: &Value) -> bool {
    let error = &body["error"];
    [&error["code"], &error["type"], &error["status"]]
        .iter()
        .filter_map(|value| value.as_str())
        .any(|code| {
            matches!(
                code,
                "moderation_blocked"
                    | "content_policy_violation"
                    | "content_filter"
                    | "safety_violation"
            )
        })
}

impl ImageGateway {
    /// Give pictures more time than text: some take minutes. `jobs` has to
    /// survive a restart.
    #[must_use]
    pub fn new(route: Route, protocol: ImageProtocol, jobs: Arc<dyn Jobs>) -> Self {
        Self {
            route: route.waiting(Duration::from_secs(600)),
            protocol,
            jobs,
            pause: Duration::from_secs(1),
        }
    }

    /// The longest one call may take.
    #[must_use]
    pub fn waiting(mut self, wait: Duration) -> Self {
        self.route = self.route.waiting(wait);
        self
    }

    /// The time between two questions about a job.
    #[must_use]
    pub const fn pausing(mut self, pause: Duration) -> Self {
        self.pause = pause;
        self
    }

    /// Describe this route for a registration.
    ///
    /// # Errors
    /// Fails if the route cannot be stored without revealing something.
    pub fn route_key(&self) -> Result<RouteKey, InvalidRoute> {
        self.route.route_key(Lane::Image, self.protocol.name())
    }

    /// Names the provider, model and account in every request it stores, so
    /// that no other connection asks about its jobs.
    fn owner(&self) -> String {
        let route = &self.route;
        let owner = [
            self.protocol.name(),
            route.root.as_str(),
            &route.model,
            &route.account,
        ];
        digest(owner.join("\n").as_bytes())[..16].to_owned()
    }

    fn sign(&self, request: RequestBuilder) -> RequestBuilder {
        match self.protocol {
            ImageProtocol::OpenAi => self.route.bearer(request),
            ImageProtocol::Flux => self.route.header(request, "x-key", ""),
            ImageProtocol::Gemini => self
                .route
                .header(request, "x-goog-api-key", "")
                .header("api-revision", gemini::REVISION),
        }
    }

    async fn make(
        &self,
        request: &ImageRequest,
        cancel: &Cancel,
    ) -> Result<ImageResult, ImageError> {
        request.check()?;
        self.route
            .permit(
                Lane::Image,
                self.protocol.name(),
                &Capability::of_image(request),
            )
            .map_err(ImageError::Unproven)?;
        let prompt = self.route.clean(&request.prompt).map_err(failure)?;
        let model = &self.route.model;
        let call = match self.protocol {
            ImageProtocol::OpenAi => openai::encode(model, &prompt, request),
            ImageProtocol::Flux => flux::encode(model, &prompt, request),
            ImageProtocol::Gemini => gemini::encode(model, &prompt, request),
        }?;
        let body = self.route.body(&call.body).map_err(failure)?;
        if cancel.is_cancelled() {
            return Err(ImageError::Cancelled);
        }
        let url = self.route.path(&call.path);
        // The account is part of it: another account buys another picture.
        let digest = digest(format!("{url}\n{}\n{body}", self.route.account).as_bytes());
        let digest = format!("{}-{digest}", self.owner());
        let ticket = self.jobs.begin(&digest).map_err(storage)?;
        let mut attempt = match self.route.begin(Lane::Image) {
            Ok(attempt) => attempt,
            Err(fault) => {
                self.jobs.settle(&ticket).map_err(storage)?;
                return Err(failure(fault));
            }
        };
        // From here on a dropped or cancelled call may have been paid for.
        attempt.receipt.outcome = Outcome::Unknown;
        attempt.receipt.ticket = Some(ticket.0.clone());
        let until = Instant::now() + self.route.wait;
        let post = self.sign(self.route.client.post(url));
        let post = post.header("content-type", "application/json").body(body);
        let reply = match self.step(post, MAX_BODY, until, cancel).await {
            Ok(reply) => reply,
            Err(Lost::Unsent) => {
                attempt.unsent();
                let error = ImageError::Later { after_ms: None };
                return Err(self.end(&mut attempt, &ticket, Outcome::Failed, error));
            }
            Err(Lost::Unknown) => return Err(ImageError::Uncertain(ticket)),
        };
        attempt.receipt.provider_request_id = reply.id.clone();
        let body = reply.json();
        // The bill counts even if the answer is a failure or unusable.
        match self.protocol {
            ImageProtocol::OpenAi => openai::bill(&mut attempt, &body),
            ImageProtocol::Gemini => gemini::bill(&mut attempt, &body),
            ImageProtocol::Flux => flux::count(&mut attempt, &body),
        }
        if !(200..300).contains(&reply.status) {
            return Err(self.refused(&mut attempt, ticket, &reply));
        }
        let made = match self.protocol {
            ImageProtocol::OpenAi => openai::read(&mut attempt, &body),
            ImageProtocol::Gemini => gemini::read(&mut attempt, &body),
            ImageProtocol::Flux => {
                let Some(job) = self.accepted(&mut attempt, &body) else {
                    return Err(ImageError::Uncertain(ticket));
                };
                // Remember the job before the first question about it. Without
                // that, a crash while waiting would lose a paid picture.
                if self.jobs.accepted(&ticket, &job).is_err() {
                    return Err(ImageError::Uncertain(ticket));
                }
                return self
                    .follow(&mut attempt, &ticket, &job, until, cancel)
                    .await
                    .map(|mut result| {
                        result.exact = Some(request.fits(&result.pictures));
                        result
                    });
            }
        };
        match made {
            Made::Pictures(pictures, quality) => {
                let mut result = self.deliver(&mut attempt, &ticket, pictures, quality);
                result.exact = Some(request.fits(&result.pictures));
                Ok(result)
            }
            Made::Unclear => Err(ImageError::Uncertain(ticket)),
            Made::Nothing => {
                Err(self.end(&mut attempt, &ticket, Outcome::Failed, ImageError::Failed))
            }
        }
    }

    /// One exchange within the time of the whole call.
    async fn step(
        &self,
        request: RequestBuilder,
        limit: usize,
        until: Instant,
        cancel: &Cancel,
    ) -> Result<Reply, Lost> {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(Lost::Unknown),
            reply = timeout_at(until, fetch(request, limit)) => reply.unwrap_or(Err(Lost::Unknown)),
        }
    }

    /// End a request whose result is known.
    fn end(
        &self,
        attempt: &mut Attempt,
        ticket: &Ticket,
        outcome: Outcome,
        error: ImageError,
    ) -> ImageError {
        attempt.receipt.outcome = outcome;
        // If this fails, the request only stays open for longer.
        let _ = self.jobs.settle(ticket);
        error
    }

    /// The request stays open until the host has stored the pictures.
    fn deliver(
        &self,
        attempt: &mut Attempt,
        ticket: &Ticket,
        pictures: Vec<Picture>,
        quality: Option<String>,
    ) -> ImageResult {
        attempt.receipt.outcome = Outcome::Completed;
        ImageResult {
            ticket: ticket.clone(),
            pictures,
            quality: quality.filter(|text| !self.route.hides()(text)),
            exact: None,
        }
    }

    fn refused(&self, attempt: &mut Attempt, ticket: Ticket, reply: &Reply) -> ImageError {
        // Something between here and the provider may have given up, or the
        // provider may have failed after its work.
        if !refused_unbilled(reply.status) {
            return ImageError::Uncertain(ticket);
        }
        attempt.rejected();
        if moderated(&reply.json()) {
            return self.end(attempt, &ticket, Outcome::Refused, ImageError::Moderated);
        }
        let fault = fault(reply);
        let outcome = if fault == Fault::Rejected {
            Outcome::Refused
        } else {
            Outcome::Failed
        };
        let error = match fault {
            Fault::Later => ImageError::Later {
                after_ms: reply
                    .retry
                    .as_ref()
                    .and_then(|wait| wait.parse::<u64>().ok())
                    .map(|seconds| seconds.min(3600) * 1000),
            },
            fault => failure(fault),
        };
        self.end(attempt, &ticket, outcome, error)
    }

    /// The job that a provider took on.
    fn accepted(&self, attempt: &mut Attempt, body: &Value) -> Option<Job> {
        let id = body["id"].as_str()?;
        let sound = (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic());
        if !sound || self.route.hides()(id) {
            return None;
        }
        attempt.receipt.provider_request_id = Some(id.into());
        let poll = body["polling_url"].as_str()?;
        self.trusted(poll)?;
        Some(Job {
            id: id.into(),
            poll: poll.into(),
        })
    }

    /// The key only goes to the provider that it belongs to.
    fn trusted(&self, poll: &str) -> Option<Url> {
        let url = Url::parse(poll).ok()?;
        let root = &self.route.root;
        let own = (url.scheme(), url.host_str(), url.port_or_known_default())
            == (root.scheme(), root.host_str(), root.port_or_known_default());
        let sound = url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && poll.len() <= 2000
            && !self.route.address_reveals(&url);
        (sound && (own || flux::family(&url) && flux::family(root))).then_some(url)
    }

    /// Ask about a job until its result is known or the time is over. These
    /// questions cost nothing, so a lost one is simply asked again.
    async fn follow(
        &self,
        attempt: &mut Attempt,
        ticket: &Ticket,
        job: &Job,
        until: Instant,
        cancel: &Cancel,
    ) -> Result<ImageResult, ImageError> {
        let uncertain = || ImageError::Uncertain(ticket.clone());
        let Some(url) = self.trusted(&job.poll) else {
            return Err(ImageError::Invalid("This job belongs to another provider"));
        };
        loop {
            let ask = self.sign(self.route.client.get(url.clone()));
            let state = match self.step(ask, MAX_NOTE, until, cancel).await {
                Ok(reply) => flux::state(&reply, &job.id),
                Err(_) => flux::State::Working,
            };
            match state {
                flux::State::Working => {}
                flux::State::Ready(body) => {
                    flux::count(attempt, &body);
                    if let Some(picture) = self.picture(&body, until, cancel).await {
                        return Ok(self.deliver(attempt, ticket, vec![picture], None));
                    }
                    // The next answer names a fresh address.
                }
                flux::State::Moderated(body) => {
                    flux::count(attempt, &body);
                    return Err(self.end(attempt, ticket, Outcome::Refused, ImageError::Moderated));
                }
                flux::State::Failed(body) => {
                    flux::count(attempt, &body);
                    return Err(self.end(attempt, ticket, Outcome::Failed, ImageError::Failed));
                }
                flux::State::Denied => return Err(ImageError::Access),
            }
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(uncertain()),
                () = sleep(self.pause) => {}
            }
            if Instant::now() >= until {
                return Err(uncertain());
            }
        }
    }

    /// The finished file lies on another host, which never receives the key.
    /// An answer cannot point this computer at any other address.
    async fn picture(&self, body: &Value, until: Instant, cancel: &Cancel) -> Option<Picture> {
        let url = Url::parse(body["result"]["sample"].as_str()?).ok()?;
        let root = &self.route.root;
        let known = flux::family(&url) || url.origin() == root.origin();
        if !known || self.route.address_reveals(&url) {
            return None;
        }
        let get = self.route.client.get(url);
        let limit = psyche_outlets::image::MAX_BYTES;
        let reply = self.step(get, limit, until, cancel).await.ok()?;
        if reply.status != 200 {
            return None;
        }
        Picture::new(reply.bytes).ok()
    }

    async fn fetch_open(
        &self,
        ticket: &Ticket,
        cancel: &Cancel,
    ) -> Result<ImageResult, ImageError> {
        if cancel.is_cancelled() {
            return Err(ImageError::Uncertain(ticket.clone()));
        }
        let open = self.jobs.open().map_err(storage)?;
        let entry = open.into_iter().find(|entry| entry.ticket == *ticket);
        let entry = entry.ok_or(ImageError::Invalid("This image request is not open"))?;
        if !entry.request.starts_with(&format!("{}-", self.owner())) {
            return Err(ImageError::Invalid("This job belongs to another provider"));
        }
        self.route
            .permit(Lane::Image, self.protocol.name(), &[])
            .map_err(ImageError::Unproven)?;
        let job = match entry.job {
            Some(job) if self.protocol == ImageProtocol::Flux => job,
            // Nothing can be asked without a name for the job.
            _ => return Err(ImageError::Uncertain(ticket.clone())),
        };
        if self.trusted(&job.poll).is_none() {
            return Err(ImageError::Invalid("This job belongs to another provider"));
        }
        // The budget already counted this purchase when it was sent.
        let mut attempt = Attempt::new(
            Lane::Image,
            self.route.model.clone(),
            self.route.account.clone(),
            self.route.hides(),
            self.route.clock.clone(),
            self.route.receipts.clone(),
        );
        attempt.receipt.outcome = Outcome::Unknown;
        attempt.receipt.ticket = Some(ticket.0.clone());
        attempt.receipt.provider_request_id = Some(job.id.clone());
        let until = Instant::now() + self.route.wait;
        self.follow(&mut attempt, ticket, &job, until, cancel).await
    }
}

impl Images for ImageGateway {
    fn create<'a>(
        &'a self,
        request: &'a ImageRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ImageResult, ImageError>> {
        Box::pin(self.make(request, cancel))
    }

    fn resume<'a>(
        &'a self,
        ticket: &'a Ticket,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<ImageResult, ImageError>> {
        Box::pin(self.fetch_open(ticket, cancel))
    }

    fn close(&self, ticket: &Ticket) -> Result<(), ImageError> {
        self.jobs.settle(ticket).map_err(storage)
    }
}

impl Subject for ImageGateway {
    fn ask<'a>(
        &'a self,
        trial: &'a Trial,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Output, Trouble>> {
        Box::pin(async move {
            let Trial::Image(request) = trial else {
                return Err(Trouble::Refused);
            };
            let mut subject = self.clone();
            subject.route = self.route.for_trial();
            match subject.make(request, cancel).await {
                // Nobody needs the picture of a trial again.
                Ok(result) if self.jobs.settle(&result.ticket).is_err() => {
                    Err(Trouble::Inconclusive)
                }
                Ok(result) => Ok(Output::Images {
                    files: result
                        .pictures
                        .iter()
                        .map(|picture| picture.bytes().to_vec())
                        .collect(),
                    quality: result.quality,
                }),
                Err(ImageError::Invalid(_) | ImageError::Unsupported(_) | ImageError::Rejected) => {
                    Err(Trouble::Refused)
                }
                Err(_) if cancel.is_cancelled() => Err(Trouble::Cancelled),
                Err(_) => Err(Trouble::Inconclusive),
            }
        })
    }

    fn reveals(&self, text: &str) -> bool {
        self.route.reveals(text)
    }
}

/// The largest size of about one megapixel that has this exact ratio, with both
/// sides divisible by 16.
fn sized(width: u32, height: u32) -> Option<(u32, u32)> {
    let (mut a, mut b) = (width, height);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let (wide, high) = (u64::from(width / a) * 16, u64::from(height / a) * 16);
    let times = ((1024 * 1024) as f64 / (wide * high) as f64).sqrt().round() as u64;
    let times = times.max(1);
    let size = (wide * times, high * times);
    // An unusual ratio may only exist in a size that no model makes.
    (size.0 * size.1 <= 4 << 20).then_some((size.0 as u32, size.1 as u32))
}

#[cfg(test)]
#[test]
fn a_ratio_becomes_an_exact_size() {
    assert_eq!(sized(1, 1), Some((1024, 1024)));
    assert_eq!(sized(1920, 1080), Some((1280, 720)));
    assert_eq!(sized(2, 3), Some((832, 1248)));
    assert_eq!(sized(1000, 999), None);
}
