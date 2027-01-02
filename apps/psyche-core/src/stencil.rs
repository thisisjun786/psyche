// SPDX-License-Identifier: AGPL-3.0-only
//! The owner's OMP Pass, an accessory from Stencil Cloud. Without a key this
//! program does what it always did. A key that cannot be used costs one line of
//! warning and never the session.
use crate::{
    accessory::{self, Keys},
    corpus::recall::Recall,
    models::RecallModels,
};
use psys_cognition::mind::{
    ports::{Judge, PortError},
    recall::{AXES, Passage, Query, RecallAdvice, RecallScore, Support, axes},
};
use psys_kit::{hands::WebAccess, judgments::CONFIDENCE};
use psys_model::{
    judgment::FailoverJudge,
    stencil::{Cloud, Notice},
};
use psys_outlets::{
    BoxFuture, Cancel, Relevance,
    budget::Allowance,
    corpus::Called,
    judgment::{Judgment, JudgmentProvider, Primitive},
    outlets::SourceRef,
    receipt::{Receipts, Saving, Savings},
};
use std::{
    ffi::OsString,
    num::NonZeroU64,
    sync::{Arc, OnceLock},
    time::Duration,
};

/// The first of these that is set holds the key or a `RIYA_` reference to it.
const KEYS: [&str; 2] = ["PSYCHE_KEY_STENCIL", "STENCIL_API_KEY"];
/// Below the home folder.
const FILE: &str = ".config/psyche/omp-pass.key";
/// Asking the keychain can open a dialog, so only the owner turns it on.
const KEYCHAIN: &str = "PSYCHE_STENCIL_KEYCHAIN";
const ACCOUNT: &str = "stencil";

const JUDGMENT: &str = "PSYCHE_STENCIL_JUDGMENT";
const SPOTLIGHT: &str = "PSYCHE_STENCIL_SPOTLIGHT";
const SEARCH: &str = "PSYCHE_STENCIL_SEARCH";
/// Conversations with the writing models of the pass.
const CHAT: &str = "PSYCHE_STENCIL_CHAT";
/// How long recall may wait for the pass, in milliseconds.
const WAIT: &str = "PSYCHE_STENCIL_WAIT_MS";
const USUAL_WAIT: Duration = Duration::from_millis(1200);

/// Show every result with this number whole, to compare. Without it none is.
const CONTROL: &str = "PSYCHE_SPOTLIGHT_CONTROL";

/// The control group that the owner asked for, to measure shortened results.
pub(crate) fn control() -> Option<NonZeroU64> {
    accessory::set(|name| std::env::var_os(name), CONTROL)?
        .parse()
        .ok()
}

/// One line for each session that meets a refusal, and a receipt of it. All
/// that the pass did then goes on in the ordinary way.
pub(crate) fn refusals(savings: Savings) -> Notice {
    Notice::new(move |status| {
        crate::report()(&refusal(status));
        savings(Saving::Refused {
            service: ACCOUNT.into(),
            status,
        });
    })
}

fn refusal(status: u16) -> String {
    let why = match status {
        401 => "its key is not accepted",
        402 => "its allowance is used up",
        403 => "it does not include this service",
        _ => "it no longer offers this service",
    };
    format!(
        "the OMP Pass was refused, because {why} (HTTP {status}). Long output is shortened on this computer alone and the usual model judges until it answers again"
    )
}

/// It has no `Debug`, because it holds the key.
pub(crate) struct Pass {
    cloud: Cloud,
    judgment: bool,
    spotlight: bool,
    search: bool,
    chat: bool,
    wait: Duration,
}

/// The pass of this process. The first call reads the settings, warns about a
/// key that cannot be used and tells the web tools. Every session shares what
/// the service asked of an earlier one.
pub(crate) fn pass() -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    let read = || {
        let keychain = || accessory::in_keychain(ACCOUNT);
        let pass = Pass::read(|name| std::env::var_os(name), &keychain);
        let pass = pass.unwrap_or_else(|why| {
            crate::report()(&format!(
                "the OMP Pass is not used, because {why}. Everything goes on without it"
            ));
            None
        });
        // A key that this refused must not serve the web tools either.
        // A session then says where the receipts go.
        let web = pass
            .as_ref()
            .map(|pass| pass.web(Arc::new(|_| {}), Notice::new(|_| {})));
        psys_kit::hands::use_web(web.unwrap_or_default());
        pass
    };
    PASS.get_or_init(read).as_ref()
}

impl Pass {
    /// `Ok(None)` without a key.
    ///
    /// # Errors
    /// Names what is wrong with the key or an address, never its value.
    fn read(
        env: impl Fn(&str) -> Option<OsString>,
        keychain: &dyn Fn() -> Result<String, String>,
    ) -> Result<Option<Self>, String> {
        let set = |name: &str| accessory::set(&env, name);
        let on = |name: &str| accessory::on(&env, name);
        let keys = Keys {
            names: KEYS,
            file: FILE,
            keychain: KEYCHAIN,
        };
        let Some((place, key)) = keys.find(&env, keychain)? else {
            return Ok(None);
        };
        let unusable = |_| format!("{place} holds no usable key");
        let mut cloud = Cloud::new(&key).map_err(unusable)?;
        let invalid = |name: &str| format!("{name} is not a safe address");
        if let Some(url) = set("STENCIL_CLOUD_URL") {
            cloud = cloud.at(&url).map_err(|_| invalid("STENCIL_CLOUD_URL"))?;
        }
        if let Some(url) = set("STENCIL_SPOTLIGHT_URL") {
            let changed = cloud.spotlight_at(&url);
            cloud = changed.map_err(|_| invalid("STENCIL_SPOTLIGHT_URL"))?;
        }
        let wait = set(WAIT).and_then(|wait| wait.parse().ok());
        Ok(Some(Self {
            cloud,
            judgment: on(JUDGMENT),
            spotlight: on(SPOTLIGHT),
            search: on(SEARCH),
            chat: on(CHAT),
            wait: wait
                .filter(|ms| (1..=60_000).contains(ms))
                .map_or(USUAL_WAIT, Duration::from_millis),
        }))
    }

    /// The key itself, to keep out of everything this program shows.
    pub fn hidden(&self) -> &str {
        self.cloud.hidden()
    }

    /// Where the writing models answer. `None` if the owner turned that off.
    pub fn chat(&self) -> Option<&Cloud> {
        self.chat.then_some(&self.cloud)
    }

    /// `usual` behind the pass. `None` if the owner turned judgments off.
    pub fn judge(
        &self,
        usual: Arc<dyn JudgmentProvider>,
        budget: Arc<dyn Allowance>,
        receipts: Receipts,
        refusals: &Notice,
    ) -> Option<Arc<FailoverJudge>> {
        let judge = self.judgment.then(|| self.cloud.judge(usual))?.ok()?;
        let clock = Arc::new(crate::live::Wall);
        let judge = judge.reporting(ACCOUNT, clock, receipts);
        Some(Arc::new(judge.metered(budget).noticing(refusals)))
    }

    /// The local model stays, and as many memories are compared as before.
    /// `told` hears every order that the pass gives.
    pub fn rerank(
        &self,
        mut models: RecallModels,
        judge: Arc<FailoverJudge>,
        told: Option<Recall>,
    ) -> RecallModels {
        models.judge = Some(Arc::new(Reranker {
            told,
            judge,
            local: models.judge.take(),
            wait: self.wait,
        }));
        models
    }

    /// Scores lines, paths and earlier turns. `None` if the owner turned that off.
    /// Each send leaves its receipt with `receipts`.
    pub fn relevance(&self, receipts: Receipts, refusals: Notice) -> Option<Arc<dyn Relevance>> {
        if !self.spotlight {
            return None;
        }
        let clock = Arc::new(crate::live::Wall);
        let spotlight = self.cloud.spotlight(clock, receipts).ok()?;
        Some(Arc::new(spotlight.noticing(refusals)))
    }

    /// What the web and file tools use.
    pub fn web(&self, receipts: Receipts, refusals: Notice) -> WebAccess {
        let search = || psys_tools::StencilSearch::with_key(self.hidden());
        WebAccess {
            search: self.search.then(search).flatten(),
            relevance: self.relevance(receipts.clone(), refusals),
            receipts: Some(receipts),
        }
    }
}

/// Orders memories with the pass and the local model side by side. Whatever
/// happens to the pass, the local scores are then already there.
struct Reranker {
    told: Option<Recall>,
    judge: Arc<FailoverJudge>,
    local: Option<Arc<dyn Judge>>,
    wait: Duration,
}

/// The local model gets as many as without a pass.
const MEMORIES: usize = 32;
/// The best of them that the pass reads. One request holds all four questions
/// about each.
const JUDGED: usize = 32 / AXES.len();
/// What recall keeps to take over the scores that came last.
const SPARE: Duration = Duration::from_millis(50);

impl Reranker {
    /// What the pass says about the first passages. If none of them fits, it also
    /// looks for one that does among the others, so that only a question without
    /// any memory gets none. They stay unread if that second look fails. It ends
    /// before `certain`, when the caller may drop what the first one said.
    async fn ask(
        &self,
        q: &Query<'_>,
        passages: &[Passage],
        sources: &[SourceRef],
        within: Duration,
        certain: tokio::time::Instant,
    ) -> Option<Vec<RecallScore>> {
        let (first, others) = passages.split_at(passages.len().min(JUDGED));
        let mut scores = self.put(q, (first, AXES.len()), sources, within).await?;
        if !others.is_empty() && scores.iter().all(|one| one.irrelevant) {
            let left = certain.saturating_duration_since(tokio::time::Instant::now());
            let left = left.saturating_sub(SPARE);
            let more = self.put(q, (others, 1), sources, left).await;
            scores.extend(more.into_iter().flatten());
        }
        Some(scores)
    }

    /// Ask about the first `count` of relevance, evidence, a contradicted premise
    /// and prompt injection. None without an answer about the relevance of each.
    async fn put(
        &self,
        q: &Query<'_>,
        (passages, count): (&[Passage], usize),
        sources: &[SourceRef],
        within: Duration,
    ) -> Option<Vec<RecallScore>> {
        let question = Arc::from(q.question);
        let prompts = passages.iter().filter_map(|one| axes(&question, one));
        let prompts = prompts.flat_map(|all| all.into_iter().take(count));
        let asked: Vec<_> = prompts
            .map(|(p, inputs)| (p, inputs, Primitive::Noul))
            .collect();
        if asked.is_empty() {
            return None;
        }
        let standing = || -> BoxFuture<'_, bool> {
            Box::pin(async {
                match q.seat {
                    Some(seat) => seat.fallen(sources).await.is_ok_and(|gone| gone.is_empty()),
                    None => true,
                }
            })
        };
        let reader = (q.owner, "recall");
        let answers = self
            .judge
            .batch_judge(reader, &asked, within, &standing, &q.cancel);
        // The service has its own end. This one also covers a slow check.
        let answers = tokio::time::timeout(within + SPARE / 2, answers)
            .await
            .ok()??;
        let model = answers.first().map(|(_, model)| *model);
        let yes = |(answer, _)| match answer {
            Judgment::Noul { yes } => Some(yes),
            _ => None,
        };
        let answers: Vec<_> = answers.into_iter().map(yes).collect();
        let mut groups = answers.chunks_exact(count);
        let score = |passage: &Passage| {
            if matches!(passage.support, Support::Missing) {
                return Some(RecallScore::unsupported());
            }
            let mut all = [None; AXES.len()];
            all[..count].copy_from_slice(groups.next()?);
            Some(RecallScore::of(all, CONFIDENCE))
        };
        let scores: Vec<_> = passages.iter().map(score).collect::<Option<_>>()?;
        if let Some(told) = &self.told {
            let called = Called::new(Some(ACCOUNT), model);
            let texts = passages.iter().map(|passage| &*passage.text);
            let orders: Vec<_> = scores.iter().map(|one| one.score).collect();
            told.ranked(called, q.question, texts, sources, Some(&orders));
        }
        scores
            .iter()
            .all(|one| one.score.is_some())
            .then_some(scores)
    }
}

/// The memories that the pass did not read behind those it did, in the order of
/// the local model. The two scales say nothing about one another. Without that
/// order recall leaves them in the one they came in.
fn followed(mut read: Vec<RecallScore>, local: Option<Vec<RecallScore>>) -> Vec<RecallScore> {
    let others = local.unwrap_or_default();
    let others = others.iter().skip(read.len()).map(|one| one.score);
    let Some(others) = others.collect::<Option<Vec<_>>>() else {
        return read;
    };
    let mut order: Vec<_> = (0..others.len()).collect();
    order.sort_by(|a, b| others[*b].total_cmp(&others[*a]));
    let mut places = vec![0.0; others.len()];
    for (place, at) in order.into_iter().enumerate() {
        places[at] = -((place + 1) as f32) / (others.len() + 1) as f32;
    }
    read.extend(places.into_iter().map(|place| RecallScore {
        score: Some(place),
        floor: None,
        // The pass has no opinion about it, and nothing else may lift it.
        advice: Some(RecallAdvice::default()),
        irrelevant: false,
    }));
    read
}

impl Judge for Reranker {
    /// Only a scoped question may leave this computer.
    fn score<'a>(
        &'a self,
        question: &'a str,
        texts: &'a [String],
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<f32>, PortError>> {
        match &self.local {
            Some(local) => local.score(question, texts, cancel),
            None => Box::pin(async { Err(PortError("missing recall context".into())) }),
        }
    }

    fn candidate_limit(&self) -> usize {
        MEMORIES
    }

    fn score_recall<'a>(
        &'a self,
        q: &'a Query<'_>,
        passages: &'a [Passage],
        sources: &'a [SourceRef],
    ) -> BoxFuture<'a, Result<Vec<RecallScore>, PortError>> {
        Box::pin(async move {
            // Recall drops every score that misses its time and says when that
            // is. Another caller only says how long it has in all. Searching
            // never takes more than two thirds of that, and scores count until
            // nine tenths, so a finished local order then waits for the rest.
            let (left, certain) = match q.score_by {
                Some(by) => {
                    let left = by.saturating_duration_since(std::time::Instant::now());
                    let left = left.saturating_sub(SPARE);
                    (left, left)
                }
                None => (q.timeout * 3 / 5, q.timeout / 5),
            };
            let within = self.wait.min(left);
            let certain = tokio::time::Instant::now() + certain.min(self.wait);
            // Scores of a model that cannot read these memories are worse than
            // the order they already have.
            let local = self.local.as_ref();
            let Some(local) = local.filter(|local| local.reads(q.question, passages)) else {
                let end = tokio::time::Instant::now() + within;
                let scores = self.ask(q, passages, sources, within, end).await;
                return scores.ok_or_else(|| PortError("the pass did not answer".into()));
            };
            let local = local.score_recall(q, passages, sources);
            let cloud = self.ask(q, passages, sources, within, certain);
            let (mut local, mut cloud) = (std::pin::pin!(local), std::pin::pin!(cloud));
            tokio::select! {
                biased;
                scores = &mut cloud => match scores {
                    Some(scores) => {
                        let others = tokio::time::timeout(SPARE, local).await;
                        Ok(followed(scores, others.ok().and_then(Result::ok)))
                    }
                    None => local.await,
                },
                // A little longer than the service has, so that its silence is noticed.
                scores = &mut local => match tokio::time::timeout_at(certain + SPARE / 2, cloud).await {
                    Ok(Some(better)) => Ok(followed(better, scores.ok())),
                    _ => scores,
                },
            }
        })
    }
}

#[cfg(test)]
#[path = "stencil/tests.rs"]
mod tests;
