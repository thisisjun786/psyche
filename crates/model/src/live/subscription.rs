// SPDX-License-Identifier: AGPL-3.0-only
//! Official subscriptions, reached the way each provider allows.
//!
//! The host names the sign-ins on this computer and their order. An official
//! client alone reads and refreshes its credential. ChatGPT is also reached
//! over HTTP, with a sign-in that Psyche holds or one that it only reads from
//! the official client. A sign-in that the provider refused for a limit is left
//! alone until that limit resets, so a request moves to the next one or stops.
//! What the account pays for is between the person and the provider: nothing
//! here holds a request back because it could be billed, unless the owner set a
//! [`Cutoff`].
mod antigravity;
mod chatgpt;
mod claude;
mod clock;
mod codex;
mod document;
pub(in crate::live) mod grok;
mod process;
mod signing;
pub(in crate::live) mod slots;
mod turn;
mod unfinished;

use super::{
    SendGuard, Thought,
    failure::later,
    transport::{MAX_ATTEMPT, SILENCE},
};
pub use chatgpt::{AuthError, BrowserLogin, DeviceLogin, Login, codex_signed_in};
pub(in crate::live) use chatgpt::{Direct, Serving};
pub use grok::oauth::{DevicePrompt, GrokSession, OAuthClient};
use psys_outlets::{
    BoxFuture, Cancel,
    budget::Completion,
    model::{Answering, Diagnostic},
    thinking::Protocol,
};
use psys_types::{At, BudgetStop, ModelError, Piece, Stop, Usage, Wire};
pub use signing::{ClientLogin, ClientStep};
pub use slots::Standing;
use slots::{Ask, Slots};
pub(in crate::live) use slots::{Halt, Seat, Slot};
use std::{
    collections::VecDeque,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    time::Duration,
};
use turn::Turn;
pub use unfinished::{SETTLES_WITHIN, settle};

/// Fixed texts a host may show. They carry no account, path or provider reply.
const EXHAUSTED: &str = "Every configured subscription sign-in has reached its limit.";
const UNAVAILABLE: &str =
    "Every configured subscription sign-in has reached its limit or needs a new sign-in.";
/// Between a fixed text and the first reset time.
const RESET: &str = " First reset: ";
const SIGN_IN: &str = "No configured subscription sign-in is ready. Sign in with the official client on this computer.";
const EXTRA_USAGE: &str = "The provider refused this request because it needs paid extra usage. Turn that on in the account or choose another model.";
const CLIENT: &str =
    "The official subscription client did not start as expected. Install or update it.";
const UNMANAGED: &str = "The official subscription client offered tools or billing that Psyche does not manage. The request was stopped.";

/// Recheck a model failure against the fixed texts before displaying it.
#[must_use]
pub fn subscription_diagnostic(reason: &str) -> Option<Diagnostic> {
    let (text, resumes) = match reason.split_once(RESET) {
        Some((text, time)) => (text, Some(At(clock::parse(time)?))),
        None => (reason, None),
    };
    [
        EXHAUSTED,
        UNAVAILABLE,
        SIGN_IN,
        EXTRA_USAGE,
        CLIENT,
        UNMANAGED,
    ]
    .into_iter()
    .find(|known| *known == text)
    .map(|text| Diagnostic { text, resumes })
}

/// Open a direct connection to the official service.
pub(in crate::live) fn direct(settings: &Subscription) -> Result<Direct, ModelError> {
    Direct::open(settings, &chatgpt::Endpoints::default())
}

fn exhausted(first: u64, all: bool) -> ModelError {
    let text = if all { EXHAUSTED } else { UNAVAILABLE };
    ModelError::Fatal(format!("{text}{RESET}{}", clock::utc(first)))
}

fn fatal(reason: &str) -> ModelError {
    ModelError::Fatal(reason.into())
}

/// Providers whose subscriptions Psyche can use.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Provider {
    /// Through the official `claude` client.
    Claude,
    /// ChatGPT over HTTP, with the official OAuth sign-in.
    ChatGpt,
    /// ChatGPT through the official `codex` client.
    Codex,
    /// The official `grok` command.
    Grok,
    /// `api.x.ai` with a sign-in made through the product's own OAuth client.
    GrokDirect,
    /// The official Antigravity client, `agy acp`.
    Antigravity,
}

impl Provider {
    pub const ALL: [Self; 6] = [
        Self::Claude,
        Self::ChatGpt,
        Self::Codex,
        Self::Grok,
        Self::GrokDirect,
        Self::Antigravity,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::ChatGpt => "chatgpt",
            Self::Codex => "codex",
            Self::Grok => "grok",
            Self::GrokDirect => "grok-direct",
            Self::Antigravity => "antigravity",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.name() == name)
    }

    /// The recorded request form that this client's requests are made from.
    #[must_use]
    pub const fn protocol(self) -> Protocol {
        match self {
            Self::Claude | Self::Grok | Self::Antigravity => Protocol::Messages,
            Self::ChatGpt | Self::Codex => Protocol::Responses,
            Self::GrokDirect => Protocol::Chat,
        }
    }

    fn harness(self) -> Result<&'static dyn Harness, ModelError> {
        match self {
            Self::Claude => Ok(&claude::Claude),
            Self::Codex => Ok(&codex::Codex),
            Self::Grok => Ok(&grok::Grok),
            Self::Antigravity => Ok(&antigravity::Antigravity),
            // These providers need no client.
            Self::ChatGpt | Self::GrokDirect => Err(fatal(CLIENT)),
        }
    }
}

/// One sign-in on this computer.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct SignIn {
    /// A public label, recorded in receipts.
    pub account: String,
    /// The official client's configuration directory, or Psyche's own if
    /// `managed`. `None` uses the official client's default. ChatGPT needs one.
    pub directory: Option<PathBuf>,
    /// Whether Psyche itself holds and renews this sign-in. Otherwise Psyche
    /// never writes to `directory`. Only ChatGPT allows this.
    pub managed: bool,
}

/// A subscription connection chosen by the host.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Subscription {
    pub provider: Provider,
    /// Only the host decides which accounts take part.
    pub sign_ins: Vec<SignIn>,
    /// The account every new conversation starts on while it is open.
    pub pin: Option<String>,
    /// Accounts to use next, in this order. The others follow by the room they
    /// have left, and in the order of `sign_ins` while that is unknown.
    pub order: Vec<String>,
    /// The official client's executable. `None` searches the usual places.
    pub program: Option<PathBuf>,
    /// A private folder that remembers reached limits across processes.
    /// It holds reset times and no credential.
    pub state: Option<PathBuf>,
    /// The product's own registration, for a provider reached over HTTP.
    pub oauth: Option<Box<OAuthClient>>,
    /// Where the owner wants an account left that can spend extra usage.
    /// Without it only a refusal of the provider closes an account.
    pub cutoff: Option<Cutoff>,
}

/// The used part of an allowance at which Psyche leaves an account that could
/// go on with paid extra usage. Only the owner switches this on. An account
/// that cannot pay is used up to its limit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cutoff(f64);

// The fraction is always a number.
impl Eq for Cutoff {}

impl Cutoff {
    /// `None` outside 1 to 100. At 100 a request can cross into extra usage.
    #[must_use]
    pub fn percent(value: f64) -> Option<Self> {
        (1.0..=100.0)
            .contains(&value)
            .then_some(Self(value / 100.0))
    }

    /// The used fraction, from 0.01 to 1.
    pub(in crate::live) const fn fraction(self) -> f64 {
        self.0
    }
}

impl Subscription {
    /// The official client's own sign-in for one account. The host runs it on
    /// the person's terminal, including over a remote shell without a browser.
    ///
    /// # Errors
    /// Fails if the account is not configured or the client is not installed.
    pub fn login(&self, account: Option<&str>) -> Result<Command, ModelError> {
        let sign_in = self.find(account).ok_or_else(|| fatal(SIGN_IN))?;
        let harness = self.provider.harness()?;
        let program = harness.program(self.program.as_deref())?;
        Ok(harness.login(&program, sign_in.directory.as_deref()))
    }

    /// Start a ChatGPT sign-in that Psyche will hold for one account. Call
    /// [`Self::renewed`] when it is finished.
    ///
    /// # Errors
    /// Fails for another provider and for a sign-in that belongs to the
    /// official client.
    pub fn chatgpt_login(&self, account: Option<&str>) -> Result<Login, AuthError> {
        let folder = self
            .find(account)
            .filter(|sign_in| self.provider == Provider::ChatGpt && sign_in.managed)
            .and_then(|sign_in| sign_in.directory.as_deref())
            .ok_or(AuthError::NotManaged)?;
        chatgpt::login(folder)
    }

    fn slot(&self, sign_in: &SignIn) -> Slot {
        let slot = Slot::new(self, sign_in);
        if self.provider == Provider::ChatGpt
            && let Some(folder) = &sign_in.directory
            && let Some(owner) = chatgpt::owner(folder, sign_in.managed)
        {
            slot.belongs_to(&owner);
        }
        slot
    }

    fn find(&self, account: Option<&str>) -> Option<&SignIn> {
        match account {
            None => self.sign_ins.first(),
            Some(name) => self.sign_ins.iter().find(|s| s.account == name),
        }
    }

    /// Forget that a sign-in failed, after the person signed in again.
    pub fn renewed(&self, account: Option<&str>) {
        if let Some(sign_in) = self.find(account) {
            self.slot(sign_in).renewed();
        }
    }

    /// What earlier requests learned about each sign-in. This asks nobody.
    #[must_use]
    pub fn standings(&self) -> Vec<Standing> {
        let standing = |sign_in| {
            let mut standing = self.slot(sign_in).standing();
            standing.needs_sign_in |= sign_in.absent();
            standing
        };
        self.sign_ins.iter().map(standing).collect()
    }
}

impl SignIn {
    /// Whether Psyche keeps this sign-in and nobody has signed in yet.
    #[must_use]
    pub fn absent(&self) -> bool {
        let folder = self.directory.as_deref().filter(|_| self.managed);
        folder.is_some_and(|folder| !chatgpt::file(folder).exists())
    }
}

/// An official client. Implementations translate one recorded request and
/// return tool calls. They never run a tool or choose another model.
trait Harness: Send + Sync {
    fn program(&self, chosen: Option<&std::path::Path>) -> Result<PathBuf, ModelError>;
    fn login(&self, program: &std::path::Path, directory: Option<&std::path::Path>) -> Command;
    /// The client's own sign-out. It forgets the sign-in of this folder only.
    /// `None` if the client cannot sign out of this folder alone.
    fn logout(
        &self,
        program: &std::path::Path,
        directory: Option<&std::path::Path>,
    ) -> Option<Command>;
    /// Report the room a sign-in has left without a model request.
    fn measure<'a>(
        &'a self,
        program: &'a std::path::Path,
        slot: &'a Arc<Slot>,
    ) -> BoxFuture<'a, ()>;
    /// Start a client that already knows the recorded conversation.
    fn open<'a>(
        &'a self,
        program: &'a std::path::Path,
        slot: &'a Arc<Slot>,
        turn: &'a Turn,
    ) -> BoxFuture<'a, Result<Box<dyn Resident>, Halt>>;
}

/// A running client that holds one conversation. Dropping it ends the client
/// and every process it started.
trait Resident: Send {
    fn slot(&self) -> &Arc<Slot>;
    /// Whether this request repeats the held conversation byte for byte and
    /// adds only what the client is waiting for.
    fn continues(&self, turn: &Turn) -> bool;
    fn resume<'a>(&'a mut self, turn: &'a Turn) -> BoxFuture<'a, Result<(), Halt>>;
    /// The next pieces. Empty while the client reports only bookkeeping.
    fn next(&mut self) -> BoxFuture<'_, Result<Vec<Piece>, Halt>>;
    /// Whether the finished answer left the client ready for another request.
    fn ready(&self) -> bool;
    /// Signs of thinking that this client's pieces leave out.
    fn thought(&self) -> Thought {
        Thought::default()
    }
}

/// A client kept between requests.
struct Kept {
    resident: Box<dyn Resident>,
    /// Whether it gave the final answer of a run that no session continues.
    /// Only a correction of that answer could still use it.
    spent: bool,
}

/// Clients kept between requests, oldest first. Parent and child sessions
/// share a connection, so more than one conversation can wait for tools.
const RESIDENTS: usize = 4;

pub(super) struct Lane {
    pub provider: Provider,
    harness: &'static dyn Harness,
    program: PathBuf,
    pub slots: Slots,
    residents: Mutex<Vec<Kept>>,
    /// The most clients to keep.
    keeps: usize,
}

/// One request on its way to a new client.
struct Opening<'l, 't> {
    lane: &'l Lane,
    turn: &'l Turn<'t>,
}

impl Ask for Opening<'_, '_> {
    type Answer = (Box<dyn Resident>, Vec<Piece>);

    fn measure<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, ()> {
        self.lane.harness.measure(&self.lane.program, slot)
    }

    fn ask<'a>(&'a self, slot: &'a Arc<Slot>) -> BoxFuture<'a, Result<Self::Answer, Halt>> {
        Box::pin(async {
            let Lane {
                harness, program, ..
            } = self.lane;
            let mut resident = harness.open(program, slot, self.turn).await?;
            let pieces = first(&mut *resident).await?;
            Ok((resident, pieces))
        })
    }
}

impl Lane {
    pub fn open(settings: &Subscription) -> Result<Self, ModelError> {
        let slots = Slots::open(settings)?;
        let harness = settings.provider.harness()?;
        Ok(Self {
            provider: settings.provider,
            harness,
            program: harness.program(settings.program.as_deref())?,
            slots,
            residents: Mutex::default(),
            keeps: RESIDENTS,
        })
    }

    /// The same client and sign-ins for one remote conversation, which keeps
    /// at most one client running between its requests.
    pub fn lend(&self, accounts: &[String]) -> Option<Self> {
        Some(Self {
            provider: self.provider,
            harness: self.harness,
            program: self.program.clone(),
            slots: self.slots.lend(accounts)?,
            residents: Mutex::default(),
            keeps: 1,
        })
    }

    /// How many clients wait for another request.
    pub fn waiting(&self) -> usize {
        self.residents().len()
    }

    /// End the clients that wait for another request.
    pub fn dismiss(&self) {
        let residents = std::mem::take(&mut *self.residents());
        drop(residents);
    }

    /// Ask the client for its version. It calls no model. `None` if it gives
    /// no usable answer.
    pub async fn version(&self) -> Option<String> {
        let mut command = process::command(&self.program);
        command.arg("--version");
        let folder = tempfile::tempdir().ok()?;
        let mut client = process::Process::spawn(command, folder, |_| {}).ok()?;
        let line = tokio::time::timeout(VERSION, client.line()).await.ok()??;
        let number = line
            .split_whitespace()
            .map(|word| word.trim_start_matches('v'))
            .find(|word| word.starts_with(|c: char| c.is_ascii_digit()))?;
        psys_outlets::capability::public_name(number).then(|| number.to_owned())
    }

    fn residents(&self) -> std::sync::MutexGuard<'_, Vec<Kept>> {
        self.residents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn take(&self, turn: &Turn) -> Option<Kept> {
        let mut residents = self.residents();
        let found = residents.iter().position(|k| k.resident.continues(turn))?;
        Some(residents.remove(found))
    }

    /// Over the limit, a finished background call ends before any client that
    /// a conversation will come back to.
    fn keep(&self, kept: Kept) {
        if !kept.resident.ready() {
            return;
        }
        let mut residents = self.residents();
        residents.push(kept);
        let ended = (residents.len() > self.keeps).then(|| {
            let spent = residents.iter().position(|k| k.spent);
            residents.remove(spent.unwrap_or(0))
        });
        // Ending a client waits for the process. Never do that under the lock.
        drop(residents);
        drop(ended);
    }

    async fn begin(
        &self,
        turn: &Turn<'_>,
        account: &mut Option<String>,
    ) -> Result<Begun, ModelError> {
        let mut failed = None;
        if let Some(mut kept) = self.take(turn) {
            let resident = &mut kept.resident;
            let slot = resident.slot().clone();
            *account = Some(slot.account.clone());
            let Some(seat) = slot.seat() else {
                self.keep(kept);
                return Err(ModelError::BudgetDeferred(BudgetStop::Busy));
            };
            let started = match resident.resume(turn).await {
                Ok(()) => first(&mut **resident).await,
                Err(halt) => Err(halt),
            };
            match started {
                Ok(pieces) => return Ok(((kept.resident, pieces), seat)),
                Err(Halt::Model(error)) => return Err(error),
                Err(Halt::Stale) => {}
                Err(Halt::Exhausted | Halt::SignedOut) => failed = Some(slot),
            }
        } else if self.keeps == 1 {
            // The new client would replace the waiting one at its end anyway.
            // A hub counts both as one, so the old one ends first.
            self.dismiss();
        }
        let opening = Opening { lane: self, turn };
        self.slots
            .serve(&turn.model, failed.as_ref(), account, &opening)
            .await
    }
}

/// A client, the first pieces of its answer and the seat it holds.
type Begun = ((Box<dyn Resident>, Vec<Piece>), Seat);

async fn first(resident: &mut dyn Resident) -> Result<Vec<Piece>, Halt> {
    loop {
        let pieces = heard(resident).await?;
        if !pieces.is_empty() {
            return Ok(pieces);
        }
    }
}

async fn heard(resident: &mut dyn Resident) -> Result<Vec<Piece>, Halt> {
    tokio::time::timeout(SILENCE, resident.next())
        .await
        .unwrap_or_else(|_| Err(later().into()))
}

fn unused(usage: &mut Usage) {
    usage.input = Some(0);
    usage.output = Some(0);
}

/// Whether the provider or every sign-in turned the request down.
fn refused(error: &ModelError) -> bool {
    match error {
        ModelError::TooLong | ModelError::Refused(_) | ModelError::BudgetDeferred(_) => true,
        ModelError::Fatal(reason) => subscription_diagnostic(reason).is_some_and(|stop| {
            [EXHAUSTED, UNAVAILABLE, SIGN_IN, EXTRA_USAGE].contains(&stop.text)
        }),
        _ => false,
    }
}

pub(super) async fn start<'a>(
    lane: &'a Lane,
    wire: &Wire,
    mut attempt: SendGuard<'a>,
    cancel: &'a Cancel,
) -> Result<Box<dyn Answering + 'a>, ModelError> {
    let deadline = tokio::time::Instant::now() + MAX_ATTEMPT;
    let turn = Turn::read(&wire.plain, attempt.format).inspect_err(|_| {
        attempt.completion = Completion::Failed;
        unused(&mut attempt.usage);
    })?;
    let begun = tokio::select! {
        biased;
        () = cancel.cancelled() => Err(ModelError::Cancelled),
        // A client can stay busy without ever answering.
        begun = tokio::time::timeout_at(
            deadline,
            lane.begin(&turn, &mut attempt.usage.account),
        ) => begun.unwrap_or_else(|_| Err(later())),
    };
    let (resident, pieces) = match begun {
        Ok((begun, seat)) => {
            attempt.seat = Some(seat);
            begun
        }
        Err(error) => {
            // A refusal costs nothing. After any other failure the provider may
            // have used tokens, and unknown is not zero.
            if error != ModelError::Cancelled {
                attempt.completion = Completion::Failed;
            }
            if refused(&error) {
                unused(&mut attempt.usage);
            }
            attempt.rejected = matches!(error, ModelError::TooLong | ModelError::Refused(_));
            return Err(error);
        }
    };
    let mut answer = Answer {
        lane,
        once: wire.once,
        resident: Some(resident),
        attempt: Some(attempt),
        cancel,
        deadline,
        pieces: VecDeque::new(),
    };
    answer.accept(pieces);
    Ok(Box::new(answer))
}

struct Answer<'a> {
    lane: &'a Lane,
    /// Whether the request belongs to no session.
    once: bool,
    resident: Option<Box<dyn Resident>>,
    attempt: Option<SendGuard<'a>>,
    cancel: &'a Cancel,
    deadline: tokio::time::Instant,
    pieces: VecDeque<Piece>,
}

impl Answer<'_> {
    fn accept(&mut self, mut pieces: Vec<Piece>) {
        let Some(attempt) = &mut self.attempt else {
            return;
        };
        for piece in &mut pieces {
            match piece {
                Piece::Text(_) | Piece::Block(_) => attempt.received(),
                Piece::Usage(usage) => {
                    // Only the host's label names the sign-in that answered.
                    usage.account = attempt.usage.account.take();
                    attempt.usage = Usage::clone(usage);
                }
                Piece::End(_) => {}
            }
        }
        self.pieces.extend(pieces);
    }

    async fn read(&mut self) -> Result<Piece, ModelError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(ModelError::Cancelled);
            }
            if let Some(piece) = self.pieces.pop_front() {
                return Ok(piece);
            }
            if tokio::time::Instant::now() >= self.deadline {
                return Err(later());
            }
            let resident = self.resident.as_deref_mut().ok_or_else(later)?;
            let heard = tokio::select! {
                biased;
                () = self.cancel.cancelled() => return Err(ModelError::Cancelled),
                heard = heard(resident) => heard,
            };
            match heard {
                Ok(pieces) => self.accept(pieces),
                Err(halt) => {
                    let model = self.attempt.as_ref().map_or("", |a| a.model.as_str());
                    return Err(self.lane.slots.interrupted(halt, model));
                }
            }
        }
    }
}

impl Answering for Answer<'_> {
    fn next(&mut self) -> BoxFuture<'_, Option<Result<Piece, ModelError>>> {
        Box::pin(async {
            self.attempt.as_ref()?;
            let result = self.read().await;
            if !matches!(result, Err(_) | Ok(Piece::End(_))) {
                return Some(result);
            }
            if let Some(attempt) = &mut self.attempt {
                if let Some(resident) = &self.resident {
                    attempt.thought.merge(resident.thought());
                }
                attempt.completion = match &result {
                    Ok(Piece::End(Stop::Done | Stop::Calls)) => Completion::Completed,
                    Err(ModelError::Cancelled) => Completion::Interrupted,
                    _ => Completion::Failed,
                };
                attempt.rejected = attempt.first_piece.is_none()
                    && matches!(
                        result,
                        Err(ModelError::TooLong | ModelError::Refused(_))
                            | Ok(Piece::End(Stop::Refused))
                    );
                if matches!(
                    result,
                    Err(ModelError::Later { .. } | ModelError::MalformedStream(_))
                        | Ok(Piece::End(Stop::CutOff))
                ) {
                    attempt.retry_reason = Some("The subscription client stopped early.");
                }
            }
            // Dropping an unfinished client is what ends a cancelled request.
            let resident = self.resident.take();
            if let (Ok(Piece::End(stop @ (Stop::Done | Stop::Calls))), Some(resident)) =
                (&result, resident)
            {
                let spent = self.once && *stop == Stop::Done;
                self.lane.keep(Kept { resident, spent });
            }
            self.attempt = None;
            Some(result)
        })
    }
}

/// How long a client may take to name its version.
const VERSION: Duration = Duration::from_secs(10);

/// How long a client may take to settle bookkeeping after an answer.
const SETTLE: Duration = Duration::from_secs(5);

#[cfg(test)]
mod tests;
