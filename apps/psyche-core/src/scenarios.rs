// SPDX-License-Identifier: AGPL-3.0-only
//! Scenarios of the person: made, tried and turned on in a conversation, and run without one.
//! Themis keeps what they say and what was agreed, the shared clock says when one is due, and a
//! run goes through the steps of Daedalus.
pub mod command;
mod official;
mod step;
mod walk;

pub(crate) use step::INSIDE;

use crate::{
    connections::{self, Connections},
    hands::{Reach, classify, worker_tool},
    live::Wall,
    pieria::{
        Approvals, Product,
        reports::book::{self, Book},
    },
    program::Failure,
    protocol::Event,
    screens,
    session::Input,
};
use psys_backend::clock::{Clock, Misfire, Plan, Schedule, When};
use psys_kit::{scenario::TOOL, served::Serves};
use psys_method::{
    pack::Packs,
    studio::{
        Available, Definition, Delivery, Effect, Kept, Part, Problem, Refused, Rehearsal, State,
        Studio, Tool,
    },
};
use psys_model::Clock as _;
use psys_outlets::{
    BoxFuture, Cancel,
    rows::{Change, RowError, again, list, read, sha256},
};
use psys_session_journal::tools::Effect as Took;
use psys_types::{ActResult, Kind, Owner};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::SyncSender,
    },
    time::{Duration, SystemTime},
};
use step::{Steps, Trying};
use walk::{Progress, Standing};

/// The account that `connections.json` names, and the tool that sends from it.
const MAIL: &str = "mail";
const SEND: &str = "mail.send";
const SCENARIO: &str = "studio/scenario/";
const RUN: &str = "studio/run/";
/// Look this often for what became due or was changed by another program.
const LOOK: Duration = Duration::from_secs(15);
/// The model reads this much of a result, and this many runs.
const SHOWN: usize = 4_000;
const RUNS: usize = 5;

pub(crate) fn failed(error: impl ToString) -> String {
    error.to_string()
}

/// The conversation of one step. Its name fits every limit on names.
fn session(run: &str, step: &str, attempt: u32) -> String {
    let name = sha256(format!("{run}\0{step}").as_bytes());
    format!("step-{}-{attempt}", &name[..32])
}

/// One scenario as it is saved.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Saved {
    kept: Kept,
    /// Where the steps of its latest version work.
    folder: PathBuf,
    /// Where those of the version that is on work.
    on_folder: Option<PathBuf>,
    /// The last try.
    rehearsal: Option<Rehearsal>,
}

/// What is installed here and may be used.
pub(crate) struct Here<'a> {
    pub product: &'a Product,
    pub connected: &'a Connections,
    pub approvals: Approvals,
    pub sessions: &'a Path,
    pub folder: PathBuf,
    /// The model and effort for the steps, empty to leave it to the settings.
    pub model: (String, String),
}

/// Gets the end of a run that was due at a time.
type Told = dyn Fn(u64, String) -> BoxFuture<'static, ()> + Send + Sync;

/// The scenarios of one person.
pub(crate) struct Scenarios {
    store: Book,
    /// Apart from the clock, which is read often.
    runs: Book,
    /// How the store looked when nothing in it had a time to wait for.
    idle: Mutex<Option<(SystemTime, u64)>>,
    /// Something had a time to wait for. Until then no connection stays open for it.
    awake: AtomicBool,
    locks: PathBuf,
    sessions: PathBuf,
    owner: Owner,
    agent: String,
    folder: PathBuf,
    available: Available,
    /// What they bring can be started as it is.
    packs: Packs,
    /// Whether the person wants a question before every act.
    asks: bool,
    mail: Option<connections::Mail>,
    steps: Steps,
}

fn available(here: &Here<'_>) -> Result<Available, Failure> {
    let asks = here.approvals == Approvals::Every;
    let mut all = Available::default();
    let mut add = |name: &str, effect, asks| {
        let asks = asks && effect != Effect::Reads;
        all.tools.insert(name.into(), Tool { effect, asks });
    };
    let reach = match here.approvals {
        Approvals::Every => Reach::Confined,
        Approvals::Workspace => Reach::Workspace,
    };
    for tool in reach.tools().iter().filter(|tool| worker_tool(&tool.name)) {
        let effect = match classify(&tool.name) {
            Kind::Read => Effect::Reads,
            _ => Effect::Writes,
        };
        add(&tool.name, effect, asks);
    }
    if here.connected.browser.is_some() {
        add(psys_kit::browser::TOOL, Effect::Acts, asks);
    }
    if here.connected.desktop.is_some() {
        add(psys_kit::desktop::TOOL, Effect::Acts, asks);
    }
    if here.connected.mail.is_some() {
        add(SEND, Effect::Sends, true);
    }
    let servers = crate::external::servers(&here.product.mcp_servers)?;
    for server in &servers {
        for name in &server.read_only {
            let name = psys_kit::external::shown(&format!("{}__{name}", server.name));
            add(&name, Effect::Reads, false);
        }
        all.connections.insert(server.name.clone());
    }
    let named = [
        (MAIL, here.connected.mail.is_some()),
        ("browser", here.connected.browser.is_some()),
        ("desktop", here.connected.desktop.is_some()),
    ];
    let named = named.into_iter().filter(|(_, there)| *there);
    all.connections.extend(named.map(|(name, _)| name.into()));
    all.packs = here.product.packs.names().map(Into::into).collect();
    Ok(all)
}

/// Until something changes, nothing can become due.
async fn rests(clock: &Clock<'_>) -> Result<bool, String> {
    let schedules = clock.schedules().await.map_err(failed)?;
    let waits = |one: &Schedule| one.standing == psys_backend::clock::Standing::Active;
    Ok(!schedules.iter().any(waits) && clock.unfinished().await.map_err(failed)?.is_empty())
}

/// Lasts until the last step of the run is gone, also if nobody waits for the run any more.
struct Lock {
    file: Option<File>,
    ending: step::Ending,
}

impl Drop for Lock {
    fn drop(&mut self) {
        self.ending.hold(self.file.take());
    }
}

impl Scenarios {
    /// # Errors
    /// The external tool servers cannot be read.
    pub fn open(here: &Here<'_>) -> Result<Self, Failure> {
        let owner = here.product.owner.clone();
        let person = sha256(format!("{}\0{}", owner.product(), owner.person()).as_bytes());
        // A step runs in the folder of its scenario, where a relative path would mean another place.
        let sessions = std::path::absolute(here.sessions)?;
        let name = format!("{}{}", book::SCENARIOS, &person[..16]);
        let root = sessions.join(&name);
        Ok(Self {
            store: Book::at(&sessions, &name),
            runs: Book::at(&sessions, &format!("{name}/{}", book::RUNS)),
            idle: Mutex::default(),
            awake: AtomicBool::default(),
            locks: root.join("locks"),
            sessions,
            owner,
            agent: here.product.agent.id.clone(),
            folder: here.folder.clone(),
            available: available(here)?,
            packs: here.product.packs.clone(),
            asks: here.approvals == Approvals::Every,
            mail: here.connected.mail.clone(),
            steps: Steps {
                sessions: root.join("steps"),
                model: here.model.clone(),
                ending: Default::default(),
            },
        })
    }

    /// What can be used, with the tools that this scenario names of a connected server. A server
    /// says which ones it has only while it runs.
    fn usable(&self, definition: &Definition) -> Available {
        let mut all = self.available.clone();
        for name in &definition.tools {
            let server = name.split_once("__").map(|(server, _)| server);
            if server.is_some_and(|server| all.connections.contains(server)) {
                let (effect, asks) = (Effect::Acts, self.asks);
                let acts = Tool { effect, asks };
                all.tools.entry(name.clone()).or_insert(acts);
            }
        }
        all
    }

    async fn saved(&self, id: &str) -> Result<(u64, Saved), String> {
        let found = read(&self.store, &format!("{SCENARIO}{id}")).await;
        let found = found.map_err(failed)?;
        found.ok_or_else(|| Refused::Unknown(id.into()).to_string())
    }

    /// Change one scenario as it is now, whoever else changes it.
    async fn change<T>(
        &self,
        id: &str,
        edit: impl Fn(&mut Studio, &mut Saved) -> Result<T, String>,
    ) -> Result<T, String> {
        let once = async || {
            let unsure = |why: String| RowError::Unsure(why);
            let (version, mut saved) = self.saved(id).await.map_err(unsure)?;
            let mut studio = Studio::from_iter([saved.kept.clone()]);
            let done = match edit(&mut studio, &mut saved) {
                Ok(done) => done,
                Err(why) => return Ok(Err(why)),
            };
            let kept = studio.get(id).map_err(|error| unsure(error.to_string()))?;
            saved.kept = kept.clone();
            let change = Change::put(format!("{SCENARIO}{id}"), version, &saved)?;
            psys_outlets::rows::RowStore::commit(&self.store, vec![change]).await?;
            Ok(Ok(done))
        };
        let done: Result<Result<T, String>, RowError> = again!(RowError, once());
        done.map_err(failed)?
    }

    async fn save(&self, definition: Definition) -> Result<Value, String> {
        let id = definition.id.clone();
        if self.saved(&id).await.is_ok() {
            self.change(&id, |studio, saved| {
                if saved.folder != self.folder {
                    saved.folder.clone_from(&self.folder);
                    // A try somewhere else says nothing about this folder.
                    saved.rehearsal = None;
                }
                studio.revise(definition.clone()).map_err(failed)?;
                Ok(())
            })
            .await?;
        } else {
            let mut studio = Studio::default();
            let kept = studio.draft(definition).map_err(failed)?.clone();
            let saved = Saved {
                kept,
                folder: self.folder.clone(),
                on_folder: None,
                rehearsal: None,
            };
            // Someone else may have taken the name in this moment.
            let change = Change::put(format!("{SCENARIO}{id}"), 0, &saved).map_err(failed)?;
            let made = psys_outlets::rows::RowStore::commit(&self.store, vec![change]);
            made.await.map_err(failed)?;
        }
        let (_, saved) = self.saved(&id).await?;
        let version = saved.kept.latest();
        let problems = version
            .definition
            .problems(&self.usable(&version.definition));
        Ok(
            json!({"saved":id,"version":version.number,"problems":told(&problems),
            "next": if problems.is_empty() { "try it" } else { "correct the problems and save it again" }}),
        )
    }

    async fn rehearse(&self, id: &str) -> Result<Value, String> {
        let (_, saved) = self.saved(id).await?;
        let studio = Studio::from_iter([saved.kept.clone()]);
        let definition = &saved.kept.latest().definition;
        let number = saved.kept.latest().number;
        let trying = Trying {
            steps: self.steps.clone(),
            folder: saved.folder.clone(),
            name: format!("{id}/try/{}", Wall.now().0),
        };
        let usable = self.usable(definition);
        let tried = studio.dry_run(id, &usable, &trying).await.map_err(failed)?;
        let passed = tried.passed();
        // A revision made meanwhile is not the one that was tried, and `on` notices.
        // The same version can also work in another folder by now, where it was not tried.
        self.change(id, |_, saved| {
            if saved.folder == trying.folder {
                saved.rehearsal = Some(tried.clone());
            }
            Ok(())
        })
        .await?;
        let mut steps = serde_json::to_value(&tried.steps).map_err(failed)?;
        shorten(&mut steps);
        Ok(json!({"tried":id,"version":number,"passed":passed,"steps":steps}))
    }

    async fn turn_on(&self, id: &str) -> Result<Value, String> {
        let (_, saved) = self.saved(id).await?;
        let definition = saved.kept.latest().definition.clone();
        let usable = self.usable(&definition);
        let turn = |studio: &mut Studio, saved: &mut Saved| {
            let untried = || Refused::Untried(id.into()).to_string();
            let tried = saved.rehearsal.as_ref().ok_or_else(untried)?;
            studio.activate(id, &usable, tried).map_err(failed)?;
            saved.on_folder = Some(saved.folder.clone());
            Ok(())
        };
        // The clock must know a scenario that runs by itself, and must not wake for one that
        // could not be turned on.
        turn(
            &mut Studio::from_iter([saved.kept.clone()]),
            &mut saved.clone(),
        )?;
        let clock = Clock::new(&self.store);
        let now = Wall.now();
        let next = match &definition.schedule {
            Some(schedule) => {
                let when = When::Cron {
                    expression: schedule.expression.clone(),
                    zone: schedule.zone.clone(),
                };
                let plan = Plan::new(when, Misfire::CoalesceOne);
                clock.put(id, plan, now).await.map_err(failed)?;
                clock.resume(id, now).await.map_err(failed)?.next_ms
            }
            None => {
                self.rest(id).await?;
                None
            }
        };
        self.change(id, turn).await?;
        let waits = self.waits(&definition, id).await?;
        Ok(
            json!({"on":id,"version":saved.kept.latest().number,"next":next.map(time),
            "waits_for_the_person":waits}),
        )
    }

    /// Deliveries of the latest version that nobody agreed to yet.
    async fn waits(&self, definition: &Definition, id: &str) -> Result<Vec<String>, String> {
        let (_, saved) = self.saved(id).await?;
        let agreed = saved.kept.agreed();
        let usable = self.usable(definition);
        let steps = definition.steps.iter();
        let waits = steps.filter(|step| {
            let tool = step.uses.as_ref().and_then(|name| usable.tools.get(name));
            tool.is_some_and(|tool| tool.asks) && !agreed.contains(&step.id.as_str())
        });
        Ok(waits.map(|step| step.id.clone()).collect())
    }

    /// Wake no more for it.
    async fn rest(&self, id: &str) -> Result<(), String> {
        match Clock::new(&self.store).pause(id).await {
            Ok(_) | Err(psys_backend::Error::NoSuch) => Ok(()),
            Err(error) => Err(failed(error)),
        }
    }

    async fn turn_off(&self, id: &str) -> Result<Value, String> {
        self.change(id, |studio, _| studio.retire(id).map_err(failed))
            .await?;
        self.rest(id).await?;
        Ok(json!({"off":id}))
    }

    async fn all_runs(&self) -> Result<Vec<Progress>, String> {
        let found = list::<Progress>(&self.runs, RUN).await.map_err(failed)?;
        let mut runs: Vec<_> = found.into_iter().map(|(.., run)| run).collect();
        runs.sort_by_key(|run| std::cmp::Reverse(run.started_ms));
        Ok(runs)
    }

    async fn save_run(&self, progress: &Progress) -> Result<(), String> {
        let key = format!("{RUN}{}", progress.id);
        let once = async || {
            let row = psys_outlets::rows::RowStore::get(&self.runs, &key).await?;
            let version = row.map_or(0, |row| row.version);
            let change = Change::put(key.clone(), version, progress)?;
            psys_outlets::rows::RowStore::commit(&self.runs, vec![change]).await
        };
        let saved: Result<(), RowError> = again!(RowError, once());
        saved.map_err(failed)
    }

    async fn progress(&self, run: &str) -> Result<Option<Progress>, String> {
        let found = read::<Progress>(&self.runs, &format!("{RUN}{run}")).await;
        Ok(found.map_err(failed)?.map(|(_, progress)| progress))
    }

    /// One program drives a run. `None` while another one does.
    fn lock(&self, run: &str) -> Result<Option<Lock>, String> {
        std::fs::create_dir_all(&self.locks).map_err(failed)?;
        let path = self.locks.join(&sha256(run.as_bytes())[..32]);
        let options = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path);
        let file = options.map_err(failed)?;
        Ok(file.try_lock().is_ok().then(|| Lock {
            file: Some(file),
            ending: self.steps.ending.clone(),
        }))
    }

    /// Begin a run of the version that is on and go through it.
    async fn begin(&self, id: &str, run: String) -> Result<Progress, String> {
        let (_, saved) = self.saved(id).await?;
        let studio = Studio::from_iter([saved.kept.clone()]);
        let usable = match saved.kept.state() {
            State::On(version) => self.usable(&version.definition),
            _ => self.available.clone(),
        };
        let pinned = studio.begin(id, &usable).map_err(failed)?;
        let folder = saved.on_folder.unwrap_or(saved.folder);
        let mut progress = Progress::new(run, pinned, folder, &usable)?;
        self.walk(&mut progress).await?;
        Ok(progress)
    }

    /// Start a scenario now.
    async fn start(
        &self,
        id: &str,
        inputs: BTreeMap<String, official::Input>,
    ) -> Result<Value, String> {
        if let Some(scenario) = self.official(id).await? {
            return self.start_official(&scenario, inputs).await;
        }
        let run = self.now(id);
        let Some(_lock) = self.lock(&run)? else {
            return Err("this run has just begun elsewhere".into());
        };
        Ok(view(&self.begin(id, run).await?))
    }

    /// Go on with a run that waits, failed or was cut off.
    async fn go_on(
        &self,
        run: &str,
        approve: Option<(&str, Option<Value>)>,
    ) -> Result<Value, String> {
        let Some(_lock) = self.lock(run)? else {
            return Err("this run is under way".into());
        };
        let found = self.progress(run).await?;
        let mut progress = found.ok_or_else(|| format!("there is no run {run:?}"))?;
        if progress.standing == Standing::Finished {
            return Err("this run has finished. Start the scenario for a new one".into());
        }
        if let Some((step, seen)) = approve {
            match &progress.standing {
                Standing::Waiting { step: waits, .. } if waits == step => {
                    // The question showed the person the arguments of this call, and nothing else.
                    if let Some(act) = progress.act(step)
                        && seen.as_ref().map(walk::sealed) != Some(walk::sealed(&act))
                    {
                        let call = json!({"do":"agree","run":run,"step":step,"act":act});
                        return Err(format!(
                            "nothing was sent or done. The person has to see what they agree to. \
                             Call it again exactly like this: {call}"
                        ));
                    }
                    self.approve(&mut progress, step).await?;
                }
                _ => return Err(format!("the run does not wait at the step {step:?}")),
            }
        }
        progress.go_on()?;
        self.walk(&mut progress).await?;
        Ok(view(&progress))
    }

    /// Run everything that is due. `told` gets the end of each run.
    pub async fn due(&self, told: &Told) -> Result<(), String> {
        // Looking would already make the store, and most people have no scenario.
        let Some(stamp) = self.store.stamp() else {
            return Ok(());
        };
        let idle = || self.idle.lock().unwrap_or_else(PoisonError::into_inner);
        if *idle() == Some(stamp) {
            return Ok(());
        }
        if !self.awake.load(Ordering::Relaxed) {
            if rests(&Clock::new(&self.store.apart())).await? {
                *idle() = Some(stamp);
                return Ok(());
            }
            self.awake.store(true, Ordering::Relaxed);
        }
        let clock = Clock::new(&self.store);
        clock.poll(Wall.now()).await.map_err(failed)?;
        for fire in clock.unfinished().await.map_err(failed)? {
            let Some(_lock) = self.lock(&fire.id)? else {
                continue;
            };
            // Another program may have dealt with it since the list was read.
            let open = clock.unfinished().await.map_err(failed)?;
            if !open.iter().any(|one| one.id == fire.id) {
                continue;
            }
            let ended = match self.progress(&fire.id).await? {
                // A program ended in the middle of it.
                Some(mut progress) if progress.standing == Standing::Running => {
                    self.walk(&mut progress).await.map(|()| Some(progress))
                }
                Some(progress) => Ok(Some(progress)),
                None if self.is_off(&fire.schedule).await? => Ok(None),
                None => self.begin(&fire.schedule, fire.id.clone()).await.map(Some),
            };
            let text = match ended {
                Ok(Some(progress)) => Some(said(&progress)),
                Ok(None) => None,
                Err(why) => Some(format!("{}: it could not run. {why}", fire.schedule)),
            };
            if let Some(text) = text {
                told(fire.scheduled_ms, text).await;
            }
            clock.finish(&fire.id).await.map_err(failed)?;
        }
        if rests(&clock).await? {
            *idle() = Some(stamp);
        }
        Ok(())
    }

    async fn is_off(&self, id: &str) -> Result<bool, String> {
        let on = |saved: &Saved| matches!(saved.kept.state(), State::On(_));
        let found = read::<Saved>(&self.store, &format!("{SCENARIO}{id}")).await;
        Ok(!found.map_err(failed)?.is_some_and(|(_, saved)| on(&saved)))
    }

    /// Look again and again until `cancel`, for a conversation that stays open.
    pub async fn watch(self: Arc<Self>, events: SyncSender<Input>, cancel: Cancel) {
        let watching = async {
            let mut told = None;
            loop {
                let (agent, events) = (self.agent.clone(), events.clone());
                let tell = move |due_ms, text| -> BoxFuture<'static, ()> {
                    let report = Event::Report {
                        promise: format!("scenario-{due_ms}"),
                        agent: agent.clone(),
                        due_ms,
                        text,
                        notify: true,
                    };
                    let events = events.clone();
                    Box::pin(async move {
                        crate::pieria::contacts::hand(&events, Input::live(report)).await;
                    })
                };
                match self.due(&tell).await {
                    Ok(()) => told = None,
                    // The next round finds the same. Say it once.
                    Err(cause) if told.as_ref() != Some(&cause) => {
                        crate::report()(&format!("scenarios do not run now ({cause})"));
                        told = Some(cause);
                    }
                    Err(_) => {}
                }
                tokio::time::sleep(LOOK).await;
            }
        };
        tokio::select! {
            () = watching => {}
            () = cancel.cancelled() => {}
        }
        self.steps.ending.over().await;
    }

    async fn all(&self) -> Result<Value, String> {
        let found = list::<Saved>(&self.store, SCENARIO).await.map_err(failed)?;
        let schedules = Clock::new(&self.store).schedules().await.map_err(failed)?;
        let waking = schedules
            .into_iter()
            .filter(|one| one.standing == psys_backend::clock::Standing::Active);
        let next: BTreeMap<_, _> = waking.map(|one| (one.id, one.next_ms)).collect();
        let scenarios = found.iter().map(|(.., saved)| {
            let version = saved.kept.latest();
            let id = &version.definition.id;
            json!({"id":id,"name":version.definition.name,"state":state(&saved.kept),
                "next":next.get(id).copied().flatten().map(time)})
        });
        let tools: BTreeMap<_, _> = (self.available.tools.iter())
            .map(|(name, tool)| (name, tool.effect))
            .collect();
        let official = self.packs.scenarios().map_err(failed)?;
        let official: Vec<_> = official.iter().map(official::brief).collect();
        Ok(
            json!({"scenarios":scenarios.collect::<Vec<_>>(),"official":official,
            "can_use":{"connections":self.available.connections,"tools":tools,
                "packs":self.available.packs,
                "servers":"A tool of a connected server is named as your own tools show it."},
            "form":psys_kit::scenario::form()}),
        )
    }

    async fn one(&self, id: &str) -> Result<Value, String> {
        let (_, saved) = self.saved(id).await?;
        let version = saved.kept.latest();
        let definition = &version.definition;
        let runs = self.all_runs().await?;
        let runs = runs.iter().filter(|run| run.definition().id == id);
        let mut tried = json!(saved.rehearsal.as_ref().map(|tried| &tried.steps));
        shorten(&mut tried);
        Ok(
            json!({"scenario":definition,"version":version.number,"state":state(&saved.kept),
            "folder":saved.folder,
            "problems":told(&definition.problems(&self.usable(definition))),
            "waits_for_the_person":self.waits(definition, id).await?,
            "last_try":tried,
            "runs":runs.take(RUNS).map(view).collect::<Vec<_>>()}),
        )
    }

    async fn answer(&self, request: Request) -> Result<Value, String> {
        match request {
            Request::List => self.all().await,
            Request::Show { id } => match self.official(&id).await? {
                Some(scenario) => {
                    let mut whole = official::whole(&scenario);
                    let runs = self.all_runs().await?;
                    let runs = runs.iter().filter(|run| run.definition().id == id);
                    whole["runs"] = runs.take(RUNS).map(view).collect();
                    Ok(whole)
                }
                None => self.one(&id).await,
            },
            Request::Save { scenario } => self.save(*scenario).await,
            Request::Try { id } => self.rehearse(&id).await,
            Request::On { id } => self.turn_on(&id).await,
            Request::Off { id } => self.turn_off(&id).await,
            Request::Start { run: Some(run), .. } => self.go_on(&run, None).await,
            Request::Start {
                id: Some(id),
                inputs,
                ..
            } => self.start(&id, inputs.unwrap_or_default()).await,
            Request::Start { .. } => Err("name a scenario or a run".into()),
            Request::Agree {
                run: Some(run),
                step,
                act,
                ..
            } => self.go_on(&run, Some((&step, act))).await,
            Request::Agree {
                id: Some(id),
                step,
                delivery: Some(delivery),
                ..
            } => {
                let agree = |studio: &mut Studio, _: &mut Saved| {
                    studio.agree(&id, &step, &delivery).map_err(failed)
                };
                self.change(&id, agree).await?;
                Ok(json!({"agreed":step,"scenario":id}))
            }
            Request::Agree { .. } => {
                Err("name the scenario, the step and its delivery, or a run and its step".into())
            }
            Request::TakeBack { id, step } => {
                let back = |studio: &mut Studio, _: &mut Saved| {
                    studio.take_back(&id, &step).map_err(failed)
                };
                self.change(&id, back).await?;
                Ok(json!({"taken_back":step,"scenario":id}))
            }
        }
    }
}

fn time(ms: u64) -> String {
    let ms = i64::try_from(ms).unwrap_or(i64::MAX);
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| String::new(), |at| at.to_string())
}

fn state(kept: &Kept) -> Value {
    match kept.state() {
        State::Draft => json!("draft"),
        State::On(version) => json!({"on":version.number}),
        State::Off => json!("off"),
    }
}

fn told(problems: &[Problem]) -> Vec<String> {
    let help = |problem: &Problem| match problem {
        Problem::Missing {
            part: Part::Tool, ..
        } => format!("{problem}. list names the tools"),
        problem => problem.to_string(),
    };
    problems.iter().map(help).collect()
}

fn short(text: &str) -> String {
    match text.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{} [cut]", &text[..end]),
        None => text.into(),
    }
}

/// Cut long results where a model reads them.
fn shorten(value: &mut Value) {
    match value {
        Value::String(text) => *text = short(text),
        Value::Array(all) => all.iter_mut().for_each(shorten),
        Value::Object(fields) => fields.values_mut().for_each(shorten),
        _ => {}
    }
}

fn view(run: &Progress) -> Value {
    let results: BTreeMap<_, _> = run
        .results
        .iter()
        .map(|(id, text)| (id, short(text)))
        .collect();
    let mut view = json!({"run":run.id,"scenario":run.definition().id,
        "started":time(run.started_ms),"standing":run.standing,"done":run.done(),
        "results":results});
    if let Standing::Waiting { step, .. } = &run.standing
        && run.cut.is_none()
        && let Some(act) = run.act(step)
    {
        view["to_agree"] = json!({"do":"agree","run":run.id,"step":step,"act":act});
    }
    view
}

/// The end of a run in words for the person.
fn said(run: &Progress) -> String {
    let name = &run.definition().name;
    match &run.standing {
        Standing::Running => format!("{name}: under way."),
        Standing::Waiting { step, why } => {
            let act = match run.act(step) {
                Some(act) if act["to"].is_array() => {
                    let to = act["to"].as_array().into_iter().flatten();
                    let to: Vec<_> = to.filter_map(Value::as_str).collect();
                    let text = act["text"].as_str().unwrap_or_default();
                    format!("\nTo: {}\n{text}", to.join(", "))
                }
                _ => String::new(),
            };
            format!(
                "{name} waits at the step {step}: {why}. Run: {}{act}",
                run.id
            )
        }
        Standing::Ended { why } => format!("{name} did not finish: {why}"),
        Standing::Finished => {
            let needed: BTreeSet<_> = (run.definition().steps.iter())
                .flat_map(|step| &step.needs)
                .collect();
            let last = run.results.iter().filter(|(id, _)| !needed.contains(id));
            let last: Vec<_> = last.map(|(_, text)| short(text.trim())).collect();
            format!("{name} is done. {}", last.join("\n\n"))
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "do", rename_all = "snake_case")]
enum Request {
    List,
    Show {
        id: String,
    },
    Save {
        scenario: Box<Definition>,
    },
    Try {
        id: String,
    },
    On {
        id: String,
    },
    Off {
        id: String,
    },
    Start {
        id: Option<String>,
        run: Option<String>,
        /// For an official one.
        inputs: Option<BTreeMap<String, official::Input>>,
    },
    Agree {
        id: Option<String>,
        run: Option<String>,
        step: String,
        delivery: Option<Delivery>,
        /// What the waiting run is about to do, as it shows it.
        act: Option<Value>,
    },
    TakeBack {
        id: String,
        step: String,
    },
}

/// The tool of a conversation.
pub(crate) struct Desk(pub Arc<Scenarios>);

impl Serves for Desk {
    fn kind(&self, args: &str) -> Kind {
        psys_kit::scenario::kind(args)
    }

    fn act(&self, args: &str) -> Result<BoxFuture<'static, ActResult>, String> {
        let request = screens::parse(TOOL, args)?;
        let scenarios = self.0.clone();
        Ok(Box::pin(async move {
            match scenarios.answer(request).await {
                Ok(answer) => ActResult::Completed(answer.to_string()),
                Err(cause) => ActResult::Failed(cause),
            }
        }))
    }

    /// What is saved can be read again, and a run that was cut off says how far it came.
    fn effect<'a>(&'a self, args: &str) -> Option<BoxFuture<'a, Took>> {
        screens::parse::<Request>(TOOL, args).ok()?;
        Some(Box::pin(async { Took::Unknown }))
    }

    fn ended(&self) -> BoxFuture<'static, bool> {
        self.0.steps.ending.over()
    }
}
