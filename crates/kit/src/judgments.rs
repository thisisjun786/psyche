// SPDX-License-Identifier: AGPL-3.0-only
//! Advice from a judge that must never stop a conversation. One product route
//! and budget serve a session. A new runner binds each snapshot.
use crate::Report;
use psys_outlets::{
    BoxFuture, Cancel, Json,
    budget::Allowance,
    commit::Commit,
    corpus::{
        Address, Called, Corpus, Episode, Module, Observation, Outcome, Reference, Step, StepKind,
        Target,
    },
    judgment::{
        FallbackReason, Judgment, JudgmentBatchRequest, JudgmentError, JudgmentOutcome,
        JudgmentOutlet, JudgmentProvider, JudgmentQuestion, JudgmentScope, JudgmentUsage,
        Primitive, Provenance, SourceCheck,
    },
};
use psys_runtime::{
    RunHealth,
    judgment::{JudgmentHost, JudgmentReceipt, JudgmentRunner},
};
use psys_types::{At, BudgetStop, Owner, SessionKey, SourceRef};
use std::{
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

pub const CONFIDENCE: f32 = 0.7;
/// How long an abandoned call may take to book its cost.
const BOOKED: Duration = Duration::from_secs(1);

/// Private host callback. Never append these to the conversation. Return
/// promptly without blocking the writer.
pub trait JudgmentObserver: Send + Sync {
    fn receipt(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt);
}

/// Hands every judgment of one conversation to a collection, also those that
/// came back with doubt or without an answer. No record has them otherwise.
/// A host [tells](Self::tell) it about other calls that leave no record.
pub struct Witness {
    corpus: Arc<dyn Corpus>,
    find: Box<dyn Fn() -> Episode + Send + Sync>,
    episode: OnceLock<Episode>,
    stream: String,
    next: AtomicU64,
    place: Option<Box<Place>>,
}

/// Where the original of a source stands.
type Place = dyn Fn(&SourceRef) -> Target + Send + Sync;

impl Witness {
    /// `process` is a name that no other run of a program has, because a
    /// judgment that is asked again is another one. `find` tells the episode `id`
    /// at the first judgment, when the journal of a new conversation has begun.
    #[must_use]
    pub fn new(
        corpus: Arc<dyn Corpus>,
        id: &str,
        find: impl Fn() -> Episode + Send + Sync + 'static,
        process: &str,
    ) -> Self {
        Self {
            stream: format!("judgment/{process}/{id}"),
            corpus,
            find: Box::new(find),
            episode: OnceLock::new(),
            next: AtomicU64::new(0),
            place: None,
        }
    }

    /// Name what each question was made from as well. A prompt is a copy, and
    /// an export has to know when somebody deletes the original.
    #[must_use]
    pub fn placing(mut self, place: impl Fn(&SourceRef) -> Target + Send + Sync + 'static) -> Self {
        self.place = Some(Box::new(place));
        self
    }

    /// The references to what an answer was made from.
    pub fn made_from<'a>(
        &'a self,
        sources: &'a [SourceRef],
    ) -> impl Iterator<Item = Reference> + 'a {
        let places = self.place.iter();
        places.flat_map(move |place| {
            sources.iter().map(move |source| Reference {
                role: "made_from".into(),
                target: place(source),
            })
        })
    }

    /// One call of a model that only advises and is no judgment, such as an
    /// embedding or a ranking.
    pub fn tell(
        &self,
        (module, kind): (Module, StepKind),
        called: Called,
        outcome: Outcome,
        body: &serde_json::Value,
        refs: Vec<Reference>,
    ) {
        self.observe(vec![Step {
            address: self.address(),
            module,
            kind,
            turn: None,
            call: Some(called),
            outcome,
            body: Json(body.to_string()),
            refs,
            at: crate::background::wall(),
        }]);
    }

    fn observe(&self, steps: Vec<Step>) {
        self.corpus.observe(Observation {
            episode: self.episode.get_or_init(&self.find).clone(),
            steps,
        });
    }

    fn address(&self) -> Address {
        Address {
            stream: self.stream.clone(),
            position: self.next.fetch_add(1, Ordering::Relaxed),
            revision: 1,
        }
    }

    fn step(
        &self,
        module: Module,
        question: &JudgmentQuestion,
        answer: Result<&JudgmentOutcome, JudgmentError>,
        (called, by): (Called, Option<Provenance>),
        sources: &[SourceRef],
    ) -> Step {
        let (kind, options) = match &question.primitive {
            Primitive::Choice { options } => ("choice", serde_json::json!(options)),
            Primitive::Score { grades } => ("score", serde_json::json!(grades)),
            Primitive::Noul => ("yes_or_no", serde_json::Value::Null),
            Primitive::Box { images } => ("box", images.len().into()),
        };
        let (outcome, said) = match answer {
            Ok(Ok(Judgment::Refused)) => (Outcome::Blocked, serde_json::Value::Null),
            Ok(Ok(judgment)) => (Outcome::Done, said(judgment)),
            Ok(Err(FallbackReason::LowConfidence)) => (Outcome::Unsure, serde_json::Value::Null),
            Ok(Err(FallbackReason::Refused)) => (Outcome::Blocked, serde_json::Value::Null),
            Ok(Err(why)) => (Outcome::Failed, format!("{why:?}").into()),
            Err(JudgmentError::Cancelled) => (Outcome::Cut, serde_json::Value::Null),
            Err(why) => (Outcome::Failed, format!("{why:?}").into()),
        };
        // The shares of a writing model are no calibrated ones, so say whose they are.
        let by = by.map(|by| match by {
            Provenance::Dedicated => "dedicated",
            Provenance::Text => "text",
            Provenance::StandIn => "stand_in",
        });
        let body = serde_json::json!({
            "question": kind, "options": options, "answer": said,
            "about": question.scope.visibility_scope, "needed": question.min_confidence,
            "asked_model": question.scope.model_path, "by": by,
        });
        let mut prompt = question.text();
        if let Primitive::Box { images } = &question.primitive {
            // A picture written out as text teaches nothing and takes megabytes.
            for image in images.iter().filter(|image| image.starts_with("data:")) {
                prompt = prompt.replace(image, "[picture]");
            }
        }
        let mut refs = vec![Reference {
            role: "prompt".into(),
            target: Target::Text(prompt),
        }];
        refs.extend(self.made_from(sources));
        Step {
            address: self.address(),
            module,
            kind: StepKind::Judgment,
            turn: None,
            call: Some(called),
            outcome,
            body: Json(body.to_string()),
            refs,
            at: question.scope.reference_timestamp,
        }
    }
}

fn said(judgment: &Judgment) -> serde_json::Value {
    match judgment {
        Judgment::Choice { probabilities } | Judgment::Score { probabilities } => {
            serde_json::json!({"probabilities": probabilities})
        }
        Judgment::Noul { yes } => serde_json::json!({"yes": yes}),
        Judgment::Box {
            image_index,
            bounds,
            confidence,
        } => serde_json::json!({
            "image": image_index, "bounds": bounds, "confidence": confidence,
        }),
        Judgment::Refused => serde_json::Value::Null,
    }
}

/// The questions of one send, what it used and who answered.
type Sent = (Vec<u64>, Option<JudgmentUsage>, Option<Provenance>);

/// The latest send for one asker, when it ended and what it used, and how many
/// judgments in a row brought it nothing. Engines share a judge, so each keeps its own.
#[derive(Clone, Default)]
pub struct Last(Arc<Mutex<Heard>>);

#[derive(Default)]
struct Heard {
    used: Option<(At, JudgmentUsage)>,
    /// Judgments in a row without an answer, and why the last one had none.
    missed: Option<(u32, Missing)>,
}

impl Last {
    fn heard(&self) -> std::sync::MutexGuard<'_, Heard> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` until a send reported what it used.
    #[must_use]
    pub fn get(&self) -> Option<(At, JudgmentUsage)> {
        self.heard().used.clone()
    }

    /// How many judgments in a row had no answer, and why the last one had none. `None`
    /// once any question was answered. Doubt and a refusal are answers.
    #[must_use]
    pub fn missed(&self) -> Option<(u32, Missing)> {
        self.heard().missed
    }

    fn note(&self, answers: &Answers) {
        use FallbackReason::{BudgetDeferred, LowConfidence, Refused};
        let why = match answers {
            // The asker had no more use for an answer.
            Err(JudgmentError::Cancelled | JudgmentError::StaleRevision) => return,
            Err(why) => Missing::Batch(*why),
            Ok(answers) => {
                let answered = |answer| matches!(answer, &Ok(_) | &Err(LowConfidence | Refused));
                if answers.iter().any(answered) {
                    self.heard().missed = None;
                    return;
                }
                // Another judgment was on its way. Nobody was asked.
                let sent = answers.iter().filter_map(|answer| answer.as_ref().err());
                let mut sent = sent.filter(|why| **why != BudgetDeferred(BudgetStop::Busy));
                match sent.next() {
                    Some(why) => Missing::Answer(*why),
                    None => return,
                }
            }
        };
        let mut heard = self.heard();
        let before = heard.missed.map_or(0, |(times, _)| times);
        heard.missed = Some((before.saturating_add(1), why));
    }
}

/// What each send of a snapshot used.
#[derive(Clone, Default)]
struct Spent(Arc<Mutex<Vec<Sent>>>, Last);

impl Spent {
    fn note(&self, receipt: &JudgmentReceipt) {
        if receipt.usage.is_some() || receipt.provenance.is_some() {
            let mut sends = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            let ids = receipt.question_ids.clone();
            sends.push((ids, receipt.usage.clone(), receipt.provenance));
            if let Some(usage) = &receipt.usage {
                self.1.heard().used = Some((crate::background::wall(), usage.clone()));
            }
        }
    }

    /// Who answered the last send that had this question, if anybody did.
    fn by(&self, question: &JudgmentQuestion) -> Option<Provenance> {
        let sends = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sends = sends.iter().rev();
        sends.find(|(ids, ..)| ids.contains(&question.id))?.2
    }

    /// The connection and model of the last send that had this question. What
    /// it does not say is the one that was asked.
    fn called(&self, question: &JudgmentQuestion, route: &str) -> Called {
        let sends = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut sends = sends.iter().rev();
        let tokens = sends
            .find(|(ids, usage, _)| usage.is_some() && ids.contains(&question.id))
            .and_then(|(_, usage, _)| Some(&usage.as_ref()?.tokens));
        let model = tokens.and_then(|tokens| tokens.model.as_deref());
        let via = tokens.and_then(|tokens| tokens.route.as_deref());
        Called::new(
            via.or(Some(route)),
            model.or(Some(&question.scope.model_path)),
        )
    }
}

/// Passes every answer on as it came, and tells the witness about it.
struct Seen<J> {
    judge: J,
    witness: Option<Arc<Witness>>,
    module: Module,
    route: String,
    spent: Spent,
    sources: Vec<SourceRef>,
}

impl<J> Seen<J> {
    fn tell(&self, questions: &[JudgmentQuestion], answers: &Answers) {
        self.spent.1.note(answers);
        let Some(witness) = &self.witness else {
            return;
        };
        let steps = questions.iter().enumerate().map(|(at, question)| {
            let answer = match answers {
                // One that is missing was not answered.
                Ok(all) => all.get(at).unwrap_or(&Err(FallbackReason::Transient)),
                Err(why) => {
                    let called = self.spent.called(question, &self.route);
                    let by = self.spent.by(question);
                    let called = (called, by);
                    return witness.step(self.module, question, Err(*why), called, &self.sources);
                }
            };
            let called = self.spent.called(question, &self.route);
            let called = (called, self.spent.by(question));
            witness.step(self.module, question, Ok(answer), called, &self.sources)
        });
        witness.observe(steps.collect());
    }
}

impl<J: JudgmentOutlet> JudgmentOutlet for Seen<J> {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.judge.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let told = self.witness.as_ref().map(|_| request.questions.clone());
            let answers = self.judge.judge(request, cancel).await;
            self.tell(&told.unwrap_or_default(), &answers);
            answers
        })
    }

    fn judge_while<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let told = self.witness.as_ref().map(|_| request.questions.clone());
            let answers = self.judge.judge_while(request, standing, cancel).await;
            self.tell(&told.unwrap_or_default(), &answers);
            answers
        })
    }
}

pub struct Route {
    key: SessionKey,
    provider: Arc<dyn JudgmentProvider>,
    budget: Arc<dyn Allowance>,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    health: OnceLock<RunHealth>,
    /// Shown once for each outage.
    outage: &'static str,
    report: Report,
    /// Whether the person has been told about the current outage.
    alerted: Arc<AtomicBool>,
    witness: Option<Arc<Witness>>,
}

struct Snapshot {
    spent: Spent,
    scope: JudgmentScope,
    health: RunHealth,
    observer: Option<Arc<dyn JudgmentObserver>>,
    seat: Arc<dyn Commit>,
    sources: Vec<SourceRef>,
    alerted: Arc<AtomicBool>,
    outage: &'static str,
    report: Report,
}

/// Judgments only advise. A judge that is down may cost a check-in, but it
/// must not stop the conversation, so an outage ends here as missing answers.
/// The runner cancels the token it was given. It gets one of its own.
struct Detached(JudgmentRunner);

type Answers = Result<Vec<JudgmentOutcome>, JudgmentError>;

/// `own` is the token of the call. Cancelling it lets the runner book what the
/// call has already cost before it returns.
async fn detach(
    mut call: BoxFuture<'_, Answers>,
    count: usize,
    own: &Cancel,
    cancel: &Cancel,
) -> Answers {
    if cancel.is_cancelled() {
        return Err(JudgmentError::Cancelled);
    }
    let result = tokio::select! {
        biased;
        result = &mut call => result,
        _ = cancel.cancelled() => {
            own.cancel();
            call.await
        }
    };
    match result {
        Err(JudgmentError::GatewayOutage) => Ok(vec![Err(FallbackReason::Transient); count]),
        result => result,
    }
}

impl JudgmentOutlet for Detached {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.0.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let (own, count) = (Cancel::default(), request.questions.len());
            detach(self.0.judge(request, &own), count, &own, cancel).await
        })
    }

    fn judge_while<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let (own, count) = (Cancel::default(), request.questions.len());
            let standing = || standing();
            let call = self.0.judge_while(request, &standing, &own);
            detach(call, count, &own, cancel).await
        })
    }
}

/// How soon to ask for the slot again. One judgment takes about a second.
const SLOT_MS: u64 = 25;

/// One judgment of a session is sent at a time. A question that finds another one on its way was
/// neither sent nor answered, so taking that for an outage would lose whatever it was asked for.
/// No turn waits for these questions, so they wait here for the slot until their own deadline.
struct Patient<J>(J);

const TAKEN: JudgmentOutcome = Err(FallbackReason::BudgetDeferred(BudgetStop::Busy));

impl<J: JudgmentOutlet> JudgmentOutlet for Patient<J> {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.0.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Answers> {
        Box::pin(async move {
            let mut answers = self.0.judge(request.clone(), cancel).await?;
            while answers.contains(&TAKEN) {
                let deadline = request.questions[0].scope.deadline;
                if crate::background::wall() >= deadline {
                    break;
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(JudgmentError::Cancelled),
                    _ = tokio::time::sleep(Duration::from_millis(SLOT_MS)) => {}
                }
                // What an earlier part of the batch was told stays, and is not paid for twice.
                let open = answers.iter().zip(&request.questions);
                let open = open.filter(|(answer, _)| **answer == TAKEN);
                let questions = open.map(|(_, question)| question.clone()).collect();
                let more = self
                    .0
                    .judge(JudgmentBatchRequest { questions }, cancel)
                    .await?;
                let open = answers.iter_mut().filter(|answer| **answer == TAKEN);
                open.zip(more).for_each(|(answer, new)| *answer = new);
            }
            Ok(answers)
        })
    }
}

/// Notices whether every question was answered. Doubt is an answer. A judge
/// that is down, late or out of budget gives none.
pub struct Watched<'a>(&'a dyn JudgmentOutlet, OnceLock<Missing>);

/// Why a question has no answer. Holds no text of the question.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    Answer(FallbackReason),
    Batch(JudgmentError),
}

impl<'a> Watched<'a> {
    pub fn new(outlet: &'a dyn JudgmentOutlet) -> Self {
        Self(outlet, OnceLock::new())
    }

    pub fn answered(&self) -> bool {
        self.missing().is_none()
    }

    /// The first cause, for the host's own log.
    pub fn missing(&self) -> Option<Missing> {
        self.1.get().copied()
    }
}

impl JudgmentOutlet for Watched<'_> {
    fn batch_cap(&self) -> Option<std::num::NonZeroUsize> {
        self.0.batch_cap()
    }

    fn judge<'a>(
        &'a self,
        request: JudgmentBatchRequest,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<JudgmentOutcome>, JudgmentError>> {
        Box::pin(async move {
            let answers = self.0.judge(request, cancel).await;
            let missing = match &answers {
                Err(error) => Some(Missing::Batch(*error)),
                Ok(answers) => answers.iter().find_map(|answer| match answer {
                    Ok(_) | Err(FallbackReason::LowConfidence) => None,
                    Err(reason) => Some(Missing::Answer(*reason)),
                }),
            };
            if let Some(missing) = missing {
                let _ = self.1.set(missing);
            }
            answers
        })
    }
}

async fn standing(seat: &dyn Commit, sources: &[SourceRef]) -> bool {
    psys_runtime::host::fallen(seat, sources)
        .await
        .is_ok_and(|gone| gone.is_empty())
}

impl JudgmentHost for Snapshot {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope == &self.scope && self.health.cause().is_none()
    }

    fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
        Box::pin(standing(self.seat.as_ref(), &self.sources))
    }

    fn record(&self, scope: &JudgmentScope, receipt: &JudgmentReceipt) {
        self.spent.note(receipt);
        if receipt
            .outcomes
            .as_ref()
            .is_ok_and(|o| o.iter().any(Result::is_ok))
        {
            self.alerted.store(false, Ordering::Relaxed);
        }
        // The shared count already has the actual charge.
        if let Some(observer) = &self.observer {
            observer.receipt(scope, receipt);
        }
    }

    fn alert_and_stop(&self, _: &JudgmentScope) {
        if !self.alerted.swap(true, Ordering::Relaxed) {
            (self.report)(self.outage);
        }
    }
}

impl Route {
    /// `outage` tells the person what goes on without the judge.
    pub fn new(
        provider: Arc<dyn JudgmentProvider>,
        key: &SessionKey,
        budget: Arc<dyn Allowance>,
        observer: Option<Arc<dyn JudgmentObserver>>,
        seat: Arc<dyn Commit>,
        (outage, report): (&'static str, Report),
    ) -> Self {
        Self {
            key: key.clone(),
            provider,
            budget,
            observer,
            seat,
            health: OnceLock::new(),
            outage,
            report,
            alerted: Arc::default(),
            witness: None,
        }
    }

    /// Hand every judgment to a collection as well.
    #[must_use]
    pub fn witnessed(mut self, witness: Option<Arc<Witness>>) -> Self {
        self.witness = witness;
        self
    }

    pub fn key(&self) -> &SessionKey {
        &self.key
    }

    /// Give the route the health of the one run it serves, before any snapshot.
    pub fn bind(&self, health: RunHealth) {
        self.health.set(health).expect("one opening per route");
    }

    /// Only a run that is still healthy and sources that still stand count.
    /// Memory asks here which of its candidates fit.
    pub fn snapshot(
        &self,
        visibility: String,
        revision: u64,
        now: At,
        deadline: At,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, impl JudgmentOutlet + use<>) {
        let told = sources.clone();
        let spent = Spent::default();
        let (scope, judge) = self.bare(visibility, (revision, now, deadline), sources, &spent);
        (scope, self.seen(judge, Module::Atropos, spent, told))
    }

    fn seen<J>(&self, judge: J, module: Module, spent: Spent, sources: Vec<SourceRef>) -> Seen<J> {
        Seen {
            judge,
            witness: self.witness.clone(),
            module,
            route: self.provider.route().into(),
            spent,
            sources,
        }
    }

    fn bare(
        &self,
        visibility: String,
        (revision, now, deadline): (u64, At, At),
        sources: Vec<SourceRef>,
        spent: &Spent,
    ) -> (JudgmentScope, Detached) {
        let scope = JudgmentScope {
            owner: self.key.owner.clone(),
            visibility_scope: visibility,
            reference_timestamp: now,
            source_revision: revision,
            model_path: self.provider.model_path().into(),
            deadline,
        };
        let host = Snapshot {
            spent: spent.clone(),
            scope: scope.clone(),
            health: self.health.get().expect("bound before opening").clone(),
            observer: self.observer.clone(),
            seat: self.seat.clone(),
            sources,
            alerted: self.alerted.clone(),
            outage: self.outage,
            report: self.report.clone(),
        };
        let runner = JudgmentRunner::new(Some(self.provider.clone()), Arc::new(host))
            .with_budget(self.budget.clone());
        (scope, Detached(runner))
    }
}

/// One question to the background model. Its metered gateway journals the
/// charge and it never reports an outage, so there is nothing to book or stop.
struct Occasion {
    spent: Spent,
    scope: JudgmentScope,
    seat: Arc<dyn Commit>,
    sources: Vec<SourceRef>,
}

impl JudgmentHost for Occasion {
    fn is_current(&self, scope: &JudgmentScope) -> bool {
        scope == &self.scope
    }

    fn is_standing<'a>(&'a self, _: &'a JudgmentScope) -> BoxFuture<'a, bool> {
        Box::pin(standing(self.seat.as_ref(), &self.sources))
    }

    fn record(&self, _: &JudgmentScope, receipt: &JudgmentReceipt) {
        self.spent.note(receipt);
    }

    fn alert_and_stop(&self, _: &JudgmentScope) {}
}

/// Who answers questions that no turn waits for: the product's dedicated judge
/// or, without one, the background model.
#[derive(Clone)]
pub enum Judge {
    Dedicated(Arc<Route>),
    Model {
        judge: Arc<dyn JudgmentProvider>,
        seat: Arc<dyn Commit>,
        owner: Owner,
        witness: Option<Arc<Witness>>,
    },
}

impl Judge {
    /// Ask once and give up after `within`. There is no answer where the judge is
    /// away, late or less than `sure`. What an abandoned call has cost is still
    /// booked.
    pub async fn ask(
        &self,
        (visibility, sources): (String, Vec<SourceRef>),
        questions: Vec<(String, Primitive)>,
        sure: f32,
        within: Duration,
        cancel: &Cancel,
    ) -> Vec<Option<Judgment>> {
        let none = vec![None; questions.len()];
        if questions.is_empty() {
            return none;
        }
        let (scope, outlet) = self.snapshot(visibility, sources);
        let question = |(id, (prompt, primitive))| JudgmentQuestion {
            id,
            scope: scope.clone(),
            prompt,
            inputs: vec![],
            primitive,
            // A stand-in for a dedicated judge has to be surer still.
            min_confidence: sure,
            depends_on: None,
        };
        let request = JudgmentBatchRequest {
            questions: (0..).zip(questions).map(question).collect(),
        };
        let own = Cancel::default();
        let mut call = outlet.judge(request, &own);
        let answers = tokio::select! {
            biased;
            answers = &mut call => answers,
            () = async {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    () = tokio::time::sleep(within) => {}
                }
            } => {
                own.cancel();
                let _ = tokio::time::timeout(BOOKED, call).await;
                return none;
            }
        };
        match answers {
            Ok(answers) if answers.len() == none.len() => {
                answers.into_iter().map(Result::ok).collect()
            }
            _ => none,
        }
    }

    /// The model that is asked first, for a person to read.
    #[must_use]
    pub fn model(&self) -> &str {
        match self {
            Self::Dedicated(route) => route.provider.model(),
            Self::Model { judge, .. } => judge.model(),
        }
    }

    /// One snapshot of the sources. Withdrawing any of them voids the answer. A question waits
    /// for its turn while another judgment of the session is on its way.
    pub fn snapshot(
        &self,
        visibility: String,
        sources: Vec<SourceRef>,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        self.snapshot_noting(visibility, sources, &Last::default())
    }

    /// The same, and `last` hears of each send.
    pub fn snapshot_noting(
        &self,
        visibility: String,
        sources: Vec<SourceRef>,
        last: &Last,
    ) -> (JudgmentScope, Box<dyn JudgmentOutlet>) {
        let now = crate::background::wall();
        let after = |ms| At(now.0.saturating_add(ms));
        let told = sources.clone();
        let spent = Spent(Arc::default(), last.clone());
        match self {
            Self::Dedicated(route) => {
                let times = (now.0, now, after(10_000));
                let (scope, runner) = route.bare(visibility, times, sources, &spent);
                let judge = route.seen(Patient(runner), Module::Lachesis, spent, told);
                (scope, Box::new(judge))
            }
            Self::Model {
                judge,
                seat,
                owner,
                witness,
            } => {
                let scope = JudgmentScope {
                    owner: owner.clone(),
                    visibility_scope: visibility,
                    reference_timestamp: now,
                    source_revision: now.0,
                    model_path: judge.model_path().into(),
                    deadline: after(judge.time_limit_ms()),
                };
                let host = Occasion {
                    spent: spent.clone(),
                    scope: scope.clone(),
                    seat: seat.clone(),
                    sources,
                };
                let runner = JudgmentRunner::new(Some(judge.clone()), Arc::new(host));
                let judge = Seen {
                    judge: Patient(Detached(runner)),
                    witness: witness.clone(),
                    module: Module::Lachesis,
                    route: judge.route().into(),
                    spent,
                    sources: told,
                };
                (scope, Box::new(judge))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_outlets::judgment::{Judgment, JudgmentQuestion, Primitive};
    use std::sync::Mutex;

    /// Serves `served` questions of each batch and finds the slot taken for the others.
    struct Slot {
        served: Mutex<Vec<usize>>,
        seen: Mutex<Vec<Vec<u64>>>,
    }

    impl Slot {
        fn new(served: &[usize]) -> Patient<Self> {
            Patient(Self {
                served: Mutex::new(served.iter().rev().copied().collect()),
                seen: Mutex::default(),
            })
        }
    }

    impl JudgmentOutlet for Slot {
        fn judge<'a>(
            &'a self,
            request: JudgmentBatchRequest,
            _: &'a Cancel,
        ) -> BoxFuture<'a, Answers> {
            request.validate().unwrap();
            let served = self.served.lock().unwrap().pop().unwrap_or(0);
            let ids: Vec<_> = request.questions.iter().map(|q| q.id).collect();
            let answers = ids.iter().enumerate().map(|(at, id)| match at < served {
                true => Ok(Judgment::Noul {
                    yes: *id as f32 / 10.0,
                }),
                false => TAKEN,
            });
            let answers = answers.collect();
            self.seen.lock().unwrap().push(ids);
            Box::pin(async { Ok(answers) })
        }
    }

    #[test]
    fn only_judgments_without_any_answer_in_a_row_are_counted() {
        let last = Last::default();
        let down = Ok(vec![Err(FallbackReason::Transient); 2]);
        let late = Ok(vec![TAKEN, Err(FallbackReason::TimedOut)]);
        last.note(&down);
        last.note(&late);
        // Neither of these asked anybody, or anybody still waited.
        last.note(&Ok(vec![TAKEN]));
        last.note(&Err(JudgmentError::Cancelled));
        let why = Missing::Answer(FallbackReason::TimedOut);
        assert_eq!(last.missed(), Some((2, why)));
        last.note(&Err(JudgmentError::InvalidRequest));
        let why = Missing::Batch(JudgmentError::InvalidRequest);
        assert_eq!(last.missed(), Some((3, why)));
        for answer in [
            Ok(Judgment::Noul { yes: 0.9 }),
            Err(FallbackReason::LowConfidence),
            Err(FallbackReason::Refused),
        ] {
            last.note(&Ok(vec![Err(FallbackReason::Transient), answer]));
            assert_eq!(last.missed(), None);
            last.note(&down);
            assert!(matches!(last.missed(), Some((1, _))));
        }
    }

    fn batch(deadline: At) -> JudgmentBatchRequest {
        let question = |id| JudgmentQuestion {
            id,
            scope: JudgmentScope {
                owner: Owner::new("desk", "person", "agent").unwrap(),
                visibility_scope: "contact/talk".into(),
                reference_timestamp: At(0),
                source_revision: 1,
                model_path: "judge".into(),
                deadline,
            },
            prompt: "Does it fit now?".into(),
            inputs: vec![],
            primitive: Primitive::Noul,
            min_confidence: CONFIDENCE,
            depends_on: None,
        };
        JudgmentBatchRequest {
            questions: (1..=3).map(question).collect(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_taken_slot_is_waited_for_and_no_answer_is_asked_for_twice() {
        let slot = Slot::new(&[0, 2, 0, 1]);
        let answers = slot.judge(batch(At(u64::MAX)), &Cancel::default()).await;
        let yes = [0.1, 0.2, 0.3].map(|yes| Ok(Judgment::Noul { yes }));
        assert_eq!(answers, Ok(yes.to_vec()));
        let seen = slot.0.seen.lock().unwrap();
        assert_eq!(*seen, [vec![1, 2, 3], vec![1, 2, 3], vec![3], vec![3]]);
    }

    /// Keeps what it is told.
    #[derive(Default)]
    struct Told(Mutex<Vec<Observation>>);

    impl Corpus for Told {
        fn observe(&self, seen: Observation) {
            self.0.lock().unwrap().push(seen);
        }

        fn signal(&self, _: psys_outlets::corpus::Signal) {}
    }

    /// Answers one question of each kind, or stops.
    struct Answered(Answers);

    impl JudgmentOutlet for Answered {
        fn judge<'a>(&'a self, _: JudgmentBatchRequest, _: &'a Cancel) -> BoxFuture<'a, Answers> {
            let answers = self.0.clone();
            Box::pin(async { answers })
        }
    }

    fn seen(told: &Arc<Told>, answers: Answers) -> Seen<Answered> {
        let owner = Owner::new("desk", "person", "agent").unwrap();
        let episode = Episode {
            id: "session/1".into(),
            owner,
            module: Module::Icarus,
            kind: psys_outlets::corpus::EpisodeKind::Conversation,
            lineage: psys_outlets::corpus::Lineage::top(
                "session/1",
                psys_outlets::corpus::Origin::Person,
            ),
            at: At(0),
        };
        Seen {
            judge: Answered(answers),
            witness: Some(Arc::new(
                Witness::new(told.clone(), "session/1", move || episode.clone(), "run-1").placing(
                    |source| {
                        Target::Original(psys_outlets::corpus::Original::Session, source.clone())
                    },
                ),
            )),
            module: Module::Lachesis,
            route: "asked-route".into(),
            spent: Spent::default(),
            sources: vec![SourceRef {
                id: "line/1".into(),
                revision: 2,
            }],
        }
    }

    #[tokio::test]
    async fn every_judgment_is_told_with_its_route_and_passed_on_unchanged() {
        let told = Arc::new(Told::default());
        let answers = Ok(vec![
            Ok(Judgment::Noul { yes: 0.9 }),
            Err(FallbackReason::LowConfidence),
            Ok(Judgment::Refused),
        ]);
        let judge = seen(&told, answers.clone());
        judge.spent.0.lock().unwrap().push((
            vec![1],
            Some(JudgmentUsage {
                tokens: psys_outlets::model::Usage {
                    route: Some("real-route".into()),
                    model: Some("real-model".into()),
                    ..Default::default()
                },
                cost_micros: None,
            }),
            Some(Provenance::StandIn),
        ));
        let cancel = Cancel::default();
        assert_eq!(judge.judge(batch(At(9)), &cancel).await, answers);
        assert_eq!(judge.judge(batch(At(9)), &cancel).await, answers);
        let told = told.0.lock().unwrap();
        let steps: Vec<_> = told.iter().flat_map(|seen| &seen.steps).collect();
        let positions: Vec<_> = steps.iter().map(|step| step.address.position).collect();
        assert_eq!(positions, [0, 1, 2, 3, 4, 5]);
        let outcomes: Vec<_> = steps[..3].iter().map(|step| step.outcome).collect();
        assert_eq!(outcomes, [Outcome::Done, Outcome::Unsure, Outcome::Blocked]);
        let called = |at: usize| {
            let call = steps[at].call.as_ref().unwrap();
            (call.route().to_owned(), call.model().to_owned())
        };
        assert_eq!(called(0), ("real-route".into(), "real-model".into()));
        // A writing model in place of the dedicated judge is marked as one.
        let by = |at: usize| {
            let body: serde_json::Value = serde_json::from_str(&steps[at].body.0).unwrap();
            body["by"].clone()
        };
        assert_eq!((by(0), by(1)), ("stand_in".into(), ().into()));
        // No send says anything about this one, so it has what was asked.
        assert_eq!(called(1), ("asked-route".into(), "judge".into()));
        assert!(steps.iter().all(|step| step.module == Module::Lachesis));
        // Each says what it was made from beside the copy of its prompt.
        for step in steps {
            let roles: Vec<_> = step.refs.iter().map(|one| &*one.role).collect();
            assert_eq!(roles, ["prompt", "made_from"]);
        }
    }

    #[tokio::test]
    async fn a_stopped_judgment_is_told_as_cut() {
        let told = Arc::new(Told::default());
        let judge = seen(&told, Err(JudgmentError::Cancelled));
        let answers = judge.judge(batch(At(9)), &Cancel::default()).await;
        assert_eq!(answers, Err(JudgmentError::Cancelled));
        let told = told.0.lock().unwrap();
        assert!(told[0].steps.iter().all(|s| s.outcome == Outcome::Cut));
        assert_eq!(told[0].steps.len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_for_the_slot_ends_with_the_deadline_or_the_caller() {
        let slot = Slot::new(&[]);
        let answers = slot.judge(batch(At(0)), &Cancel::default()).await;
        assert_eq!(answers, Ok(vec![TAKEN; 3]));
        let cancel = Cancel::default();
        let (request, stop) = (batch(At(u64::MAX)), cancel.clone());
        let stopping = async move {
            tokio::time::sleep(Duration::from_secs(2)).await;
            stop.cancel();
        };
        let (answers, ()) = tokio::join!(slot.judge(request, &cancel), stopping);
        assert_eq!(answers, Err(JudgmentError::Cancelled));
    }
}
