// SPDX-License-Identifier: AGPL-3.0-only
//! Typed decisions from Stencil Cloud with the product's own judge behind them.
//! The service is an accessory, so its failure is never one of the session.
use super::{Answers, DecisionProtocol, JudgmentGateway, Seen, answers, now, wire::picture};
use crate::{
    Clock,
    stencil::{GEMINI_DECISION, JEV, Notice, Shared, Standing},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use psys_outlets::{
    At, BoxFuture, Cancel, Owner, budget::Allowance, image::size, judgment::*, receipt::Receipts,
};
use psys_types::Usage;
use std::{
    num::NonZeroUsize,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::Duration,
};
use tokio::time::Instant;

const ATTEMPT: Duration = Duration::from_secs(10);
/// Waits between the attempts of one request.
const PAUSES: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(1)];
/// All attempts and pauses.
const CLOUD_MS: u64 = 31_500;
/// A shorter silence says nothing about the service.
const TELLING: Duration = Duration::from_secs(1);

const JEV_QUESTIONS: usize = 32;
/// Jev reads 32K tokens. The estimate below is high, and this leaves room for
/// what the service adds.
const JEV_TOKENS: usize = 28_000;
const JEV_PICTURES: [&str; 3] = ["png", "jpeg", "jpg"];
const JEV_PICTURE_BYTES: usize = 16 << 20;
const JEV_PIXELS: std::ops::RangeInclusive<u32> = 280..=1568;
const GEMINI_PICTURES: [&str; 5] = ["png", "jpeg", "jpg", "webp", "gif"];
const GEMINI_PICTURE_BYTES: usize = 11_500_000;

/// Made by [`Cloud::judge`](crate::stencil::Cloud::judge). Jev answers what
/// fits it, Gemini Decision 2 answers longer text and other pictures, and the
/// usual judge answers whenever the service does not. A writing model is then
/// marked as [`Provenance::StandIn`], so that its numbers do not pass for the
/// calibrated ones of the service.
///
/// It never reports a [`ProviderError::GatewayOutage`], not even one of the
/// usual judge. The caller then has no advice and goes on.
pub struct FailoverJudge {
    path: String,
    jev: Leg,
    gemini: Leg,
    usual: Arc<dyn JudgmentProvider>,
    known: Arc<Answers>,
}

struct Leg {
    gateway: JudgmentGateway,
    standing: Standing,
}

/// The questions were cancelled or withdrawn, so the usual judge does not get
/// them either.
struct Ended;

impl FailoverJudge {
    pub(crate) fn new(
        url: &str,
        key: &str,
        usual: Arc<dyn JudgmentProvider>,
        shared: &Shared,
    ) -> Result<Self, &'static str> {
        let leg = |model, pictures, standing: &Standing| {
            let cap = NonZeroUsize::new(super::MAX_BATCH).expect("a batch");
            let gateway = JudgmentGateway::new(
                url,
                DecisionProtocol::SystemOne,
                model,
                Some(key),
                cap,
                true,
            )?;
            Ok::<_, &'static str>(Leg {
                gateway: gateway.on_stencil(pictures).waiting(ATTEMPT),
                standing: standing.clone(),
            })
        };
        Ok(Self {
            path: format!("stencil-failover+{}", usual.model_path()),
            jev: leg(JEV, &JEV_PICTURES, &shared.jev)?,
            gemini: leg(GEMINI_DECISION, &GEMINI_PICTURES, &shared.gemini)?,
            usual,
            known: shared.answers.clone(),
        })
    }

    fn each(mut self, change: impl Fn(JudgmentGateway) -> JudgmentGateway) -> Self {
        self.jev.gateway = change(self.jev.gateway);
        self.gemini.gateway = change(self.gemini.gateway);
        self
    }

    /// Report every send to the service. The usual judge reports its own.
    #[must_use]
    pub fn reporting(self, account: &str, clock: Arc<dyn Clock>, receipts: Receipts) -> Self {
        self.each(|leg| leg.reporting(account.into(), clock.clone(), receipts.clone()))
    }

    /// Tell this session's host once if the service refuses.
    #[must_use]
    pub fn noticing(mut self, notice: &Notice) -> Self {
        for leg in [&mut self.jev, &mut self.gemini] {
            leg.standing.rest = leg.standing.rest.noticing(notice.clone());
        }
        self
    }

    /// Admit every send to the service to this budget. The usual judge has to
    /// meter itself, with [`JudgmentGateway::metered`] or as a
    /// [`ModelJudge`](super::ModelJudge) over a metered gateway. Leave the
    /// runner's budget unset. It admits a batch once, and a batch can take
    /// several sends here.
    ///
    /// Once a reply says that nobody is billed, further sends leave the budget
    /// alone until a reply says otherwise.
    #[must_use]
    pub fn metered(self, budget: Arc<dyn Allowance>) -> Self {
        self.each(|leg| JudgmentGateway {
            budget: Some(budget.clone()),
            ..leg
        })
    }

    /// Ask independent questions together, which takes about as long as one
    /// question alone. The answers are in the order of `asked`. `None` if the
    /// service does not answer all of them within `within`. The usual judge is
    /// not asked, so the caller goes on in its own way. Each answer has the
    /// name of the model that gave it. Each of `asked` is a prompt, its inputs and
    /// the form of its answer.
    pub async fn batch_judge(
        &self,
        (owner, visibility): (&Owner, &str),
        asked: &[(String, Vec<Input>, Primitive)],
        within: Duration,
        standing: &SourceCheck<'_>,
        cancel: &Cancel,
    ) -> Option<Vec<(Judgment, &str)>> {
        let from = u64::try_from(now().as_millis()).unwrap_or(u64::MAX);
        let within = u64::try_from(within.as_millis()).unwrap_or(u64::MAX);
        let scope = JudgmentScope {
            owner: owner.clone(),
            visibility_scope: visibility.into(),
            reference_timestamp: At(from),
            source_revision: 0,
            model_path: self.path.clone(),
            deadline: At(from.saturating_add(within)),
        };
        let mut all = Vec::with_capacity(asked.len());
        for batch in asked.chunks(JEV_QUESTIONS) {
            let questions: Vec<_> = (0..)
                .zip(batch)
                .map(|(id, (prompt, inputs, primitive))| JudgmentQuestion {
                    id,
                    scope: scope.clone(),
                    prompt: prompt.clone(),
                    inputs: inputs.clone(),
                    primitive: primitive.clone(),
                    min_confidence: 0.0,
                    depends_on: None,
                })
                .collect();
            if cancel.is_cancelled() || !standing().await {
                return None;
            }
            let answers = self.ask(&questions, 0, standing, cancel, &mut None).await;
            let answers = answers.ok()??.into_iter();
            let model = self.leg(&questions)?.gateway.model_path();
            all.extend(answers.map(|(_, answer)| (answer, model)));
        }
        Some(all)
    }

    /// The model that can take these questions, if either can.
    fn leg(&self, questions: &[JudgmentQuestion]) -> Option<&Leg> {
        let shown = questions.iter().find_map(|question| {
            let Primitive::Box { images } = &question.primitive else {
                return None;
            };
            images.first()
        });
        let shown = match shown {
            None => None,
            // Nobody but the host can look up any other reference.
            Some(reference) => Some(picture(reference)?),
        };
        if questions.len() <= JEV_QUESTIONS
            && tokens(questions) <= JEV_TOKENS
            && shown.is_none_or(suits_jev)
        {
            return Some(&self.jev);
        }
        let suits = shown.is_none_or(|(kind, data)| {
            GEMINI_PICTURES.contains(&kind) && data.len() / 4 * 3 <= GEMINI_PICTURE_BYTES
        });
        suits.then_some(&self.gemini)
    }

    /// `Ok(None)` leaves the questions to the usual judge, which needs `usual`
    /// milliseconds.
    async fn ask(
        &self,
        questions: &[JudgmentQuestion],
        usual: u64,
        standing: &SourceCheck<'_>,
        cancel: &Cancel,
        spent: &mut Option<JudgmentUsage>,
    ) -> Result<Option<Vec<(u64, Judgment)>>, Ended> {
        let Some(leg) = self.leg(questions) else {
            return Ok(None);
        };
        let model = leg.gateway.model_path();
        let key = answers::key(model, questions);
        if let Some(answers) = self.known.get(&key, questions) {
            *spent = Some(nothing(&leg.gateway));
            return Ok(Some(answers));
        }
        let Standing { rest, exempt } = &leg.standing;
        if rest.resting() {
            return Ok(None);
        }
        // Leave the usual judge its time, or half of what there is.
        let from = u64::try_from(now().as_millis()).unwrap_or(u64::MAX);
        let left = questions[0].scope.deadline.0.saturating_sub(from);
        let ours = left.saturating_sub(usual).max(left / 2).min(CLOUD_MS);
        let deadline = At(from.saturating_add(ours));
        let until = Instant::now() + Duration::from_millis(ours);
        let questions = scoped(questions.iter(), model, deadline);
        let mut pauses = PAUSES.into_iter();
        loop {
            // Another caller's failures say nothing about this attempt.
            let gateway = JudgmentGateway {
                failures: Arc::default(),
                budget: (leg.gateway.budget.clone()).filter(|_| !exempt.load(Relaxed)),
                ..leg.gateway.clone()
            };
            let (started, mut seen) = (Instant::now(), Seen::default());
            let response = gateway.observed(&questions, cancel, &mut seen).await;
            add(spent, response.usage, seen.free || !seen.sent);
            if let Some(billed) = seen.billed {
                exempt.store(!billed, Relaxed);
            }
            if cancel.is_cancelled() {
                return Err(Ended);
            }
            if let Ok(answers) = response.answers {
                self.known.put(key, &answers);
                return Ok(Some(answers));
            }
            if !seen.sent || seen.late && started.elapsed() < TELLING {
                return Ok(None);
            }
            // An unusable answer was paid for, so do not buy a second one.
            let passing = seen.late || matches!(seen.status, None | Some(408 | 500..=599));
            let pause = pauses
                .next()
                .filter(|pause| passing && seen.wait.is_none() && Instant::now() + *pause < until);
            let Some(pause) = pause else {
                let status = seen.status.filter(|_| !seen.late);
                rest.after(status, seen.wait);
                return Ok(None);
            };
            tokio::select! {
                () = cancel.cancelled() => return Err(Ended),
                () = tokio::time::sleep(pause) => {}
            }
            if !standing().await {
                return Err(Ended);
            }
            if rest.resting() {
                return Ok(None);
            }
        }
    }

    async fn ask_usual(
        &self,
        questions: &[JudgmentQuestion],
        standing: &SourceCheck<'_>,
        cancel: &Cancel,
        spent: &mut Option<JudgmentUsage>,
    ) -> Result<(Vec<(u64, Judgment)>, Provenance), ProviderError> {
        // The caller sent boxes along because the service finds them. Decline
        // those alone, so that the other questions still get their answers.
        let boxes = self.usual.supports_box();
        let (known, declined): (Vec<_>, Vec<_>) = questions
            .iter()
            .partition(|q| boxes || !matches!(q.primitive, Primitive::Box { .. }));
        if known.is_empty() {
            return Err(ProviderError::Unsupported);
        }
        let deadline = questions[0].scope.deadline;
        let known = scoped(known.into_iter(), self.usual.model_path(), deadline);
        let standing = || standing();
        let response = self.usual.send_while(&known, &standing, cancel).await;
        add(spent, response.usage, false);
        let provenance = match response.provenance {
            Provenance::Dedicated => Provenance::Dedicated,
            Provenance::Text | Provenance::StandIn => Provenance::StandIn,
        };
        match response.answers {
            Ok(mut answers) => {
                answers.extend(declined.iter().map(|q| (q.id, Judgment::Refused)));
                Ok((answers, provenance))
            }
            Err(ProviderError::GatewayOutage) => Err(ProviderError::Transient),
            Err(error) => Err(error),
        }
    }
}

fn scoped<'a>(
    questions: impl Iterator<Item = &'a JudgmentQuestion>,
    path: &str,
    deadline: At,
) -> Vec<JudgmentQuestion> {
    let mut questions: Vec<_> = questions.cloned().collect();
    for question in &mut questions {
        question.scope.model_path = path.into();
        question.scope.deadline = deadline;
    }
    questions
}

/// A high estimate. English and code take three to four letters per token,
/// other scripts up to two tokens per letter.
fn tokens(questions: &[JudgmentQuestion]) -> usize {
    let text = |text: &str| {
        let plain = text.bytes().filter(u8::is_ascii).count();
        plain.div_ceil(2) + 2 * (text.chars().count() - plain)
    };
    let shared = SharedInputs::of(questions);
    let each = |question: &JudgmentQuestion| {
        let words = shared.question(question);
        40 + match &question.primitive {
            Primitive::Choice { options } => {
                text(&words) + options.iter().map(|o| 8 + text(o)).sum::<usize>()
            }
            Primitive::Score { grades } => text(&words) + 8 * grades.len(),
            Primitive::Noul => text(&words),
            // The prompt repeats the picture, which travels on its own.
            Primitive::Box { images } => {
                let words = images
                    .iter()
                    .fold(words, |words, image| words.replace(image, ""));
                text(&words)
            }
        }
    };
    let before = shared.inputs().map_or(0, |inputs: String| text(&inputs));
    before + questions.iter().map(each).sum::<usize>()
}

fn suits_jev((kind, data): (&str, &str)) -> bool {
    if !JEV_PICTURES.contains(&kind) || data.len() / 4 * 3 > JEV_PICTURE_BYTES {
        return false;
    }
    let Ok(bytes) = BASE64_STANDARD.decode(data) else {
        return false;
    };
    // The file itself says what it is.
    matches!(bytes.first(), Some(0x89 | 0xff))
        && size(&bytes)
            .is_some_and(|(wide, high)| JEV_PIXELS.contains(&wide) && JEV_PIXELS.contains(&high))
}

/// The cost of an answer that was already here.
fn nothing(gateway: &JudgmentGateway) -> JudgmentUsage {
    JudgmentUsage {
        tokens: Usage {
            input: Some(0),
            output: Some(0),
            model: Some(gateway.model_path().into()),
            route: Some(gateway.route().into()),
            ..Usage::default()
        },
        cost_micros: Some(0),
    }
}

/// Add what one send cost. An unknown count makes the sum unknown, and the
/// model is the one that was asked last.
fn add(total: &mut Option<JudgmentUsage>, part: Option<JudgmentUsage>, free: bool) {
    let part = match part {
        Some(part) => part,
        None if free => return,
        None => JudgmentUsage {
            tokens: Usage::default(),
            cost_micros: None,
        },
    };
    let Some(before) = total.take() else {
        *total = Some(part);
        return;
    };
    let both = |a: Option<u64>, b: Option<u64>| Some(a?.saturating_add(b?));
    // An absent cache count is not an unknown one.
    let either = |a: Option<u64>, b: Option<u64>| match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
    };
    *total = Some(JudgmentUsage {
        tokens: Usage {
            input: both(before.tokens.input, part.tokens.input),
            output: both(before.tokens.output, part.tokens.output),
            cache_read: either(before.tokens.cache_read, part.tokens.cache_read),
            cache_write: either(before.tokens.cache_write, part.tokens.cache_write),
            ..part.tokens
        },
        cost_micros: both(before.cost_micros, part.cost_micros),
    });
}

impl JudgmentProvider for FailoverJudge {
    fn model_path(&self) -> &str {
        &self.path
    }

    fn model(&self) -> &str {
        self.jev.gateway.model()
    }

    /// Of the one that is asked last. An answer names the one that gave it.
    fn route(&self) -> &str {
        self.usual.route()
    }

    /// Whatever one leg leaves has to fit in one send of the usual judge.
    fn batch_cap(&self) -> NonZeroUsize {
        self.usual.batch_cap().min(self.jev.gateway.batch_cap())
    }

    fn supports_box(&self) -> bool {
        true
    }

    fn time_limit_ms(&self) -> u64 {
        self.usual.time_limit_ms().saturating_add(CLOUD_MS)
    }

    fn send<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(async move {
            self.send_while(questions, &|| Box::pin(async { true }), cancel)
                .await
        })
    }

    fn send_while<'a>(
        &'a self,
        questions: &'a [JudgmentQuestion],
        standing: &'a SourceCheck<'a>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, JudgmentResponse> {
        Box::pin(async move {
            let mut usage = None;
            let known = questions
                .first()
                .is_some_and(|question| question.scope.model_path == self.path);
            let answers = if !known {
                Err(ProviderError::Transient)
            } else {
                let usual = self.usual.time_limit_ms();
                match (self.ask(questions, usual, standing, cancel, &mut usage)).await {
                    Ok(Some(answers)) => Ok((answers, Provenance::Dedicated)),
                    Err(Ended) => Err(ProviderError::Transient),
                    // The caller reports a withdrawal.
                    Ok(None) if cancel.is_cancelled() || !standing().await => {
                        Err(ProviderError::Transient)
                    }
                    Ok(None) => {
                        self.ask_usual(questions, standing, cancel, &mut usage)
                            .await
                    }
                }
            };
            let (answers, provenance) = match answers {
                Ok((answers, provenance)) => (Ok(answers), provenance),
                Err(error) => (Err(error), Provenance::default()),
            };
            JudgmentResponse {
                answers,
                usage,
                provenance,
            }
        })
    }
}
