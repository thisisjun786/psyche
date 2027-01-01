// SPDX-License-Identifier: AGPL-3.0-only
//! Local models for memory recall. Opening them never reaches the network.
//! Without them Moirai still finds memories by words, links and time.
use crate::{cli::Exit, config, program::Failure};
use psys_cognition::mind::{
    engine::Engine as Mind,
    ports::{Embed, Judge, PortError, RankJudge, Use},
};
use psys_embed::{
    DEFAULT_EMBED, DEFAULT_JUDGE, Error, LocalEmbed, LocalJudge, PREVIOUS_EMBED, PREVIOUS_JUDGE,
};
use psys_outlets::{BoxFuture, Cancel, Ranked, Rerank};
use std::{
    env,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

const CACHE: &str = "PSYCHE_EMBED_CACHE";
pub(crate) const EMBED: &str = "PSYCHE_EMBED_MODEL";
const JUDGE: &str = "PSYCHE_JUDGE_MODEL";

/// Where one model comes from. Moirai sees only the `Embed` and `Judge` ports,
/// so another provider needs a variant here and an arm in [`RecallModels::fill`].
/// Values that name no provider are refused, which keeps new forms available.
#[derive(Debug, PartialEq, Eq)]
enum Source {
    Off,
    /// A provider that the host has already opened. The local default stands in
    /// for it if its files are here. Nothing is said if they are not.
    Remote,
    /// An ID in the catalog of `psys-embed`.
    Local(String),
}

/// Which models recall uses and the folder that holds the local ones.
#[derive(Debug, PartialEq, Eq)]
struct Settings {
    /// `None` without a home folder. Recall then has no models to open.
    cache: Option<PathBuf>,
    embed: Source,
    judge: Source,
}

impl Settings {
    fn read(lookup: impl Fn(&str) -> Option<OsString>) -> Result<Self, Failure> {
        let set = |name| lookup(name).filter(|value| !value.is_empty());
        let model = |name, default: &str| match set(name) {
            None => Ok(Source::Local(default.to_owned())),
            Some(value) => match value.to_str() {
                Some("off" | "none") => Ok(Source::Off),
                Some(id) => Ok(Source::Local(id.to_owned())),
                None => Err(Failure::new(Exit::Config, format!("{name} must be UTF-8"))),
            },
        };
        Ok(Self {
            embed: model(EMBED, DEFAULT_EMBED)?,
            judge: model(JUDGE, DEFAULT_JUDGE)?,
            cache: set(CACHE).map(PathBuf::from).or_else(|| {
                let home = config::home_from(&lookup).ok()?;
                Some(home.join("models"))
            }),
        })
    }
}

fn unusable(name: &str) -> Failure {
    Failure::new(
        Exit::Config,
        format!("{name} must be off or a supported model ID"),
    )
}

/// `psyche models fetch`: the only path that downloads model files.
///
/// # Errors
/// Fails on invalid settings, a failed download or unexpected bytes.
pub fn execute(args: &[String], out: &mut impl Write) -> Result<Exit, Failure> {
    if !matches!(args, [_, action] if action == "fetch") {
        return Err(Failure::new(Exit::Usage, "expected models fetch"));
    }
    let settings = Settings::read(|name| env::var_os(name))?;
    let cache = settings
        .cache
        .ok_or_else(|| Failure::new(Exit::Config, format!("set {CACHE}, PSYCHE_HOME or HOME")))?;
    if settings.embed == Source::Off && settings.judge == Source::Off {
        writeln!(out, "both recall models are off")?;
    }
    // Opening refuses an unknown ID or the wrong role before it reads a file.
    // Check both settings first, so a mistake costs no download.
    if let Source::Local(id) = &settings.embed
        && let Err(Error::Model) = LocalEmbed::open(&cache, id)
    {
        return Err(unusable(EMBED));
    }
    if let Source::Local(id) = &settings.judge
        && let Err(Error::Model) = LocalJudge::open(&cache, id)
    {
        return Err(unusable(JUDGE));
    }
    for (name, model) in [(EMBED, settings.embed), (JUDGE, settings.judge)] {
        let Source::Local(model) = model else {
            continue;
        };
        psys_embed::fetch(&cache, &model).map_err(|error| match error {
            Error::Model => unusable(name),
            other => Failure::new(Exit::Failed, other.to_string()),
        })?;
        writeln!(out, "{model} ready")?;
    }
    Ok(Exit::Success)
}

/// The reranking model of this computer, for the owner to run by hand.
///
/// # Errors
/// Says how to get it if it is not here.
pub(crate) fn reranker() -> Result<Arc<dyn Rerank>, Failure> {
    let settings = Settings::read(|name| env::var_os(name))?;
    let Source::Local(id) = &settings.judge else {
        return Err(Failure::new(Exit::Config, format!("{JUDGE} is off")));
    };
    let mut failed = Vec::new();
    let model = opened(JUDGE, &settings, &mut failed, |cache| {
        Ok(Arc::new(Shortlist(LocalJudge::open(cache, id)?)) as _)
    })?;
    model.ok_or_else(|| {
        let why = failed.join("; ");
        Failure::new(Exit::Config, format!("{why}. Run psyche models fetch"))
    })
}

/// Models that a host attaches to Moirai. The default has none. Any provider
/// works. A durable index of another vector size is left out of the session.
#[derive(Clone, Default)]
pub struct RecallModels {
    pub embed: Option<Arc<dyn Embed>>,
    /// A model of this computer that answers while `embed` does not. It keeps
    /// an index of its own, for which PostgreSQL takes vectors of 384 numbers.
    pub shadow: Option<Arc<dyn Embed>>,
    pub judge: Option<Arc<dyn Judge>>,
}

impl RecallModels {
    pub(crate) fn attach(&self, mut engine: Mind) -> Mind {
        if let Some(embed) = &self.embed {
            engine = engine.with_embed(embed.clone());
        }
        if let Some(shadow) = &self.shadow {
            engine = engine.with_shadow(shadow.clone());
        }
        if let Some(judge) = &self.judge {
            engine = engine.with_judge(judge.clone());
        }
        engine
    }

    /// The same engine for background work, which must end when `stop` does.
    pub(crate) fn stopping(&self, engine: Mind, stop: Cancel) -> Mind {
        let wrap = |model: &Option<Arc<dyn Embed>>| {
            let (model, stop) = (model.clone()?, stop.clone());
            Some(Arc::new(Stopping { model, stop }) as Arc<dyn Embed>)
        };
        let models = Self {
            embed: wrap(&self.embed),
            shadow: wrap(&self.shadow),
            judge: None,
        };
        models.attach(engine)
    }

    /// The models this process selected. Each is loaded once and shared by
    /// all its sessions. A missing or damaged model is reported and left out.
    /// `remote` takes the place of the local embedding model, which then stands
    /// in for it.
    ///
    /// # Errors
    /// Fails on a setting that names no supported model.
    pub(crate) fn local(judge: bool, remote: Option<Arc<dyn Embed>>) -> Result<Self, Failure> {
        static LOADED: Mutex<RecallModels> = Mutex::new(RecallModels {
            embed: None,
            shadow: None,
            judge: None,
        });
        let mut settings = Settings::read(|name| env::var_os(name))?;
        if !judge {
            settings.judge = Source::Off;
        }
        if remote.is_some() {
            settings.embed = Source::Remote;
        }
        let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
        let notice = loaded.fill(&settings)?;
        if let Some(notice) = notice {
            eprintln!("psyche: {notice}");
        }
        let local = loaded.embed.clone();
        let (embed, shadow) = match remote {
            Some(remote) => (Some(remote), local),
            None => (local, None),
        };
        Ok(Self {
            embed,
            shadow,
            judge: loaded.judge.clone().filter(|_| judge),
        })
    }

    fn fill(&mut self, settings: &Settings) -> Result<Option<String>, Failure> {
        let mut failed = Vec::new();
        if let (None, Source::Local(id)) = (&self.embed, &settings.embed) {
            self.embed = opened(EMBED, settings, &mut failed, |cache| {
                Ok(Arc::new(LocalEmbed::open(cache, id)?) as _)
            })?;
            // An update must not take search by meaning away from someone who
            // fetched the earlier default. The next fetch brings the new one,
            // and the index then starts over under its name.
            if let (None, Some(cache), DEFAULT_EMBED) = (&self.embed, &settings.cache, &**id)
                && let Ok(previous) = LocalEmbed::open(cache, PREVIOUS_EMBED)
            {
                self.embed = Some(Arc::new(previous));
            }
        }
        if let (None, Source::Remote, Some(cache)) = (&self.embed, &settings.embed, &settings.cache)
            && let Ok(local) = LocalEmbed::open(cache, DEFAULT_EMBED)
        {
            self.embed = Some(Arc::new(local));
        }
        if let (None, Source::Local(id)) = (&self.judge, &settings.judge) {
            let open = |cache: &Path, id: &str| {
                let model = Shortlist(LocalJudge::open(cache, id)?);
                Ok::<_, Error>(Arc::new(RankJudge(Arc::new(model))) as Arc<dyn Judge>)
            };
            self.judge = opened(JUDGE, settings, &mut failed, |cache| open(cache, id))?;
            // The earlier default still orders what is all in English.
            if let (None, Some(cache), DEFAULT_JUDGE) = (&self.judge, &settings.cache, &**id) {
                self.judge = open(cache, PREVIOUS_JUDGE).ok();
            }
        }
        if failed.is_empty() {
            return Ok(None);
        }
        let rest = if self.embed.is_some() || settings.embed == Source::Remote {
            "Memory still searches by meaning and words"
        } else {
            "Memory still searches by words"
        };
        Ok(Some(format!(
            "{}. {rest}. Run psyche models fetch, or set the model to off.",
            failed.join("; ")
        )))
    }
}

/// `None` for a model that cannot be used now, with the reason in `failed`.
fn opened<T>(
    name: &str,
    settings: &Settings,
    failed: &mut Vec<String>,
    open: impl FnOnce(&Path) -> Result<T, Error>,
) -> Result<Option<T>, Failure> {
    let missing = || std::io::Error::from(std::io::ErrorKind::NotFound).into();
    let result = settings.cache.as_deref().ok_or_else(missing).and_then(open);
    let reason = match result {
        Ok(model) => return Ok(Some(model)),
        Err(Error::Model) => return Err(unusable(name)),
        Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => "is not downloaded",
        Err(Error::Digest(_)) => "is damaged",
        Err(_) => "cannot be opened",
    };
    let role = if name == EMBED {
        "embedding"
    } else {
        "reranking"
    };
    failed.push(format!("the {role} model {reason}"));
    Ok(None)
}

/// A worker selects its next step without a cancel signal, and that step can
/// first embed a long history. Refuse the rest once the program stops. Lines
/// without a vector are embedded on the next open.
struct Stopping {
    model: Arc<dyn Embed>,
    stop: Cancel,
}

impl Embed for Stopping {
    fn name(&self) -> &str {
        self.model.name()
    }

    fn dims(&self) -> usize {
        self.model.dims()
    }

    fn floor(&self) -> Option<f32> {
        self.model.floor()
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
        purpose: Use,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, PortError>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => Err(PortError("stopped".into())),
                rows = self.model.embed(texts, purpose, cancel) => rows,
            }
        })
    }

    fn embed_each<'a>(
        &'a self,
        texts: &'a [String],
        cancel: &'a Cancel,
        ready: &'a mut (dyn FnMut(usize, Vec<f32>) + Send),
    ) -> BoxFuture<'a, Result<(), PortError>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => Err(PortError("stopped".into())),
                done = self.model.embed_each(texts, cancel, ready) => done,
            }
        })
    }
}

/// Rerank only the best matches. Each pair is a separate inference and recall
/// drops every score when the whole list misses its time limit.
struct Shortlist<R>(R);

impl<R: Rerank> Rerank for Shortlist<R> {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn cap(&self) -> usize {
        self.0.cap().min(32)
    }

    fn reads(&self, query: &str, documents: &[String]) -> bool {
        self.0.reads(query, documents)
    }

    fn floor(&self) -> Option<f32> {
        self.0.floor()
    }

    fn rerank<'a>(
        &'a self,
        query: &'a str,
        documents: &'a [String],
        top: Option<usize>,
        cancel: &'a Cancel,
    ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
        self.0.rerank(query, documents, top, cancel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psys_cognition::mind::recall::{Passage, Support};

    fn settings(values: &[(&str, &str)]) -> Settings {
        Settings::read(|name| {
            let (_, value) = values.iter().find(|(key, _)| *key == name)?;
            Some(value.into())
        })
        .ok()
        .unwrap()
    }

    #[test]
    fn settings_default_to_both_models_below_the_home_folder() {
        assert_eq!(
            settings(&[("HOME", "/user"), (EMBED, "")]),
            Settings {
                cache: Some("/user/.psyche/models".into()),
                embed: Source::Local(DEFAULT_EMBED.into()),
                judge: Source::Local(DEFAULT_JUDGE.into()),
            }
        );
        assert_eq!(
            settings(&[
                ("PSYCHE_HOME", "/home"),
                (CACHE, "/cache"),
                (EMBED, "BAAI/bge-small-en-v1.5"),
                (JUDGE, "off"),
            ]),
            Settings {
                cache: Some("/cache".into()),
                embed: Source::Local("BAAI/bge-small-en-v1.5".into()),
                judge: Source::Off,
            }
        );
        assert_eq!(settings(&[(EMBED, "none")]).embed, Source::Off);
    }

    /// The tokenizer of the default embedding model.
    const TOKENIZER: &str = "a6dd38d692ac1caa6d5dbc195d92f1f978b5c74ec60e02ed15fdf04404742fe3";

    #[test]
    #[ignore = "requires both fetched defaults and the previous one in PSYCHE_EMBED_CACHE"]
    fn the_previous_model_serves_until_the_new_one_is_fetched() {
        let all = PathBuf::from(env::var_os(CACHE).unwrap());
        let dir = tempfile::tempdir().unwrap();
        for file in std::fs::read_dir(&all).unwrap().map(Result::unwrap) {
            if file.file_name() != TOKENIZER {
                std::fs::copy(file.path(), dir.path().join(file.file_name())).unwrap();
            }
        }
        let open = |folder: &Path, values: &[(&str, &str)]| {
            let folder = (CACHE, folder.to_str().unwrap());
            let mut models = RecallModels::default();
            let all = [&[folder, (JUDGE, "off")], values].concat();
            let notice = models.fill(&settings(&all)).ok().unwrap();
            (models.embed.map(|embed| embed.name().to_owned()), notice)
        };
        let (name, notice) = open(dir.path(), &[]);
        assert_eq!(name.as_deref(), Some(PREVIOUS_EMBED));
        assert!(notice.unwrap().contains("psyche models fetch"));
        // Nothing stands in for a model that the owner chose, or for none.
        assert_eq!(open(dir.path(), &[(EMBED, "off")]), (None, None));
        let (name, notice) = open(&all, &[]);
        assert_eq!((name.as_deref(), notice), (Some(DEFAULT_EMBED), None));
    }

    /// The weights of the default reranker.
    const WEIGHTS: &str = "c866580692c6bf274b11ca622db4329f4cbfd6f08f96af964badc31d748ef243";

    #[test]
    #[ignore = "requires the fetched default reranker and the previous one in PSYCHE_EMBED_CACHE"]
    fn the_previous_reranker_serves_english_until_the_new_one_is_fetched() {
        let all = PathBuf::from(env::var_os(CACHE).unwrap());
        let dir = tempfile::tempdir().unwrap();
        for file in std::fs::read_dir(&all).unwrap().map(Result::unwrap) {
            if file.file_name() != WEIGHTS {
                std::fs::copy(file.path(), dir.path().join(file.file_name())).unwrap();
            }
        }
        let korean = [Passage {
            text: "열쇠는 서랍에 있다.".into(),
            support: Support::Itself,
        }];
        let values = |folder: &Path| {
            let folder = (CACHE, folder.to_str().unwrap());
            settings(&[folder, (EMBED, "off")])
        };
        for (folder, name, told) in [
            (dir.path(), PREVIOUS_JUDGE, true),
            (&all, DEFAULT_JUDGE, false),
        ] {
            let mut models = RecallModels::default();
            let notice = models.fill(&values(folder)).ok().unwrap();
            assert_eq!(notice.is_some(), told);
            let judge = models.judge.unwrap();
            assert_eq!(judge.name(), Some(name));
            assert_eq!(judge.reads("열쇠는 어디 있어?", &korean), !told);
        }
    }

    #[test]
    fn missing_and_damaged_models_leave_word_search_with_one_notice() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        // No folder at all, an empty folder, then a damaged file in it.
        for (values, reason) in [
            (&[][..], "embedding model is not downloaded"),
            (&[(CACHE, path)], "embedding model is not downloaded"),
            (&[(CACHE, path)], "embedding model is damaged"),
        ] {
            if reason.ends_with("damaged") {
                std::fs::write(dir.path().join(TOKENIZER), "{}").unwrap();
            }
            let mut models = RecallModels::default();
            let notice = models.fill(&settings(values)).ok().unwrap().unwrap();
            assert!(models.embed.is_none() && models.judge.is_none());
            assert!(notice.contains(reason), "{notice}");
            assert!(notice.contains("reranking model is not downloaded"));
            assert!(notice.contains("psyche models fetch"));
        }
        let off = settings(&[(EMBED, "off"), (JUDGE, "off")]);
        let quiet = RecallModels::default().fill(&off).ok().unwrap();
        assert_eq!(quiet, None);
    }

    #[test]
    fn the_local_judge_gets_32_memories_and_none_it_cannot_read() {
        struct English;
        impl Rerank for English {
            fn name(&self) -> &str {
                "english"
            }
            fn cap(&self) -> usize {
                usize::MAX
            }
            fn reads(&self, query: &str, documents: &[String]) -> bool {
                query.is_ascii() && documents.iter().all(|text| text.is_ascii())
            }
            fn rerank<'a>(
                &'a self,
                _: &'a str,
                _: &'a [String],
                _: Option<usize>,
                _: &'a Cancel,
            ) -> BoxFuture<'a, Result<Vec<Ranked>, PortError>> {
                unreachable!("only asked what it reads")
            }
        }
        let judge = RankJudge(Arc::new(Shortlist(English)));
        assert_eq!(judge.candidate_limit(), 32);
        let passage = |text: &str| Passage {
            text: text.into(),
            support: Support::Itself,
        };
        let (english, korean) = (passage("The keys are here."), passage("열쇠는 여기 있다."));
        assert!(judge.reads("Where are the keys?", std::slice::from_ref(&english)));
        assert!(!judge.reads("열쇠는 어디 있어?", std::slice::from_ref(&english)));
        assert!(!judge.reads("Where are the keys?", &[english, korean]));
    }

    #[test]
    fn a_model_of_the_wrong_kind_is_a_setting_error() {
        for (name, value) in [(EMBED, DEFAULT_JUDGE), (JUDGE, "private-marker")] {
            let Err(Failure(exit, cause)) =
                RecallModels::default().fill(&settings(&[(CACHE, "/missing"), (name, value)]))
            else {
                panic!("accepted {value}");
            };
            assert_eq!(exit, Exit::Config);
            assert!(cause.contains(name) && !cause.contains(value));
        }
    }
}
