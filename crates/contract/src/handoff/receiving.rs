// SPDX-License-Identifier: AGPL-3.0-only
//! The app that takes the work. Its own person approves, its own core accepts.
use super::{Decline, Link, Message, Refusal, Reply, Report, Request, Result, Status};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Two apps may choose the same ID, so the asking app is part of the name.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub app: String,
    pub id: String,
}

/// What is not known to have ended yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Working {
    /// Whether the accepted work itself is still open.
    pub main: bool,
    /// Everything it started, by the core's own IDs.
    pub children: BTreeSet<String>,
    stopping: bool,
    /// The app restarted since. The work may have ended without a word.
    checking: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Job {
    /// A stop came first. The request must not run if it still arrives.
    NeverReceived,
    Held {
        request: Request,
        approved: bool,
    },
    Declined(Request, Decline),
    Working(Request, Working),
    Stopped(Request),
    Finished(Request, Box<Report>),
}

impl Job {
    fn request(&self) -> Option<&Request> {
        match self {
            Self::NeverReceived => None,
            Self::Held { request, .. }
            | Self::Declined(request, _)
            | Self::Working(request, _)
            | Self::Stopped(request)
            | Self::Finished(request, _) => Some(request),
        }
    }

    fn status(&self) -> Status {
        match self {
            Self::NeverReceived => Status::NeverReceived,
            Self::Held { .. } => Status::Waiting,
            Self::Declined(_, why) => Status::Declined(*why),
            Self::Working(_, work) if work.stopping => Status::Stopping,
            Self::Working(_, work) if work.checking => Status::Checking,
            Self::Working(..) => Status::Running,
            Self::Stopped(_) => Status::Stopped,
            Self::Finished(_, report) => Status::Finished(report.clone()),
        }
    }
}

type Jobs = BTreeMap<String, BTreeMap<String, Job>>;

/// Every request this app ever got. Keep it, since it is what stops a repeated
/// request from running again.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "Saved")]
pub struct Inbox {
    person: String,
    jobs: Jobs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    person: String,
    jobs: Jobs,
}

impl From<Saved> for Inbox {
    fn from(Saved { person, mut jobs }: Saved) -> Self {
        for job in jobs.values_mut().flat_map(BTreeMap::values_mut) {
            if let Job::Working(_, work) = job {
                work.checking = true;
            }
        }
        Self { person, jobs }
    }
}

impl Inbox {
    /// `person` is the receiving app's own person, authenticated by its host.
    pub fn new(person: &str) -> Self {
        Self {
            person: person.into(),
            jobs: Jobs::new(),
        }
    }

    /// Answer the other app. This never starts work. After a stop, end what
    /// [`Inbox::to_stop`] lists.
    pub fn handle(&mut self, link: &Link, message: Message) -> Reply {
        let app = link.peer();
        let (id, status) = match message {
            Message::Offer(request) => (request.id.clone(), self.offer(link, *request)),
            Message::Inquire { id, attempt } => {
                let job = self.jobs.get(app).and_then(|jobs| jobs.get(&id));
                let status = job.map_or(Status::Unknown { attempt }, Job::status);
                (id, status)
            }
            Message::Stop { id } => {
                let jobs = self.jobs.entry(app.into()).or_default();
                let job = jobs.entry(id.clone()).or_insert(Job::NeverReceived);
                stop(job);
                (id, job.status())
            }
        };
        Reply { id, status }
    }

    fn offer(&mut self, link: &Link, request: Request) -> Status {
        let jobs = self.jobs.entry(link.peer().into()).or_default();
        if let Some(job) = jobs.get(&request.id) {
            return match job.request() {
                Some(known) if *known != request => Status::Declined(Decline::ReusedId),
                _ => job.status(),
            };
        }
        if request.check().is_err() {
            return Status::Declined(Decline::Invalid);
        }
        if !link.ours.abilities.contains(&request.ability) {
            return Status::Declined(Decline::Ability);
        }
        let id = request.id.clone();
        let approved = false;
        jobs.insert(id, Job::Held { request, approved });
        Status::Waiting
    }

    fn job(&mut self, key: &Key) -> Result<&mut Job> {
        let jobs = self.jobs.get_mut(&key.app);
        jobs.and_then(|jobs| jobs.get_mut(&key.id))
            .ok_or(Refusal::NoSuchWork)
    }

    fn working(&mut self, key: &Key) -> Result<&mut Working> {
        match self.job(key)? {
            Job::Working(_, work) => Ok(work),
            _ => Err(Refusal::State),
        }
    }

    /// What to show the person before asking.
    pub fn request(&self, key: &Key) -> Option<&Request> {
        self.jobs.get(&key.app)?.get(&key.id)?.request()
    }

    pub fn status(&self, key: &Key) -> Option<Status> {
        Some(self.jobs.get(&key.app)?.get(&key.id)?.status())
    }

    /// This app's person agrees to exactly this request. Nothing runs yet.
    pub fn approve(&mut self, key: &Key, person: &str) -> Result<()> {
        if person != self.person {
            return Err(Refusal::Person);
        }
        match self.job(key)? {
            Job::Held { approved, .. } => {
                *approved = true;
                Ok(())
            }
            _ => Err(Refusal::State),
        }
    }

    /// The person or the core says no, up to the moment of acceptance.
    pub fn decline(&mut self, key: &Key, why: Decline) -> Result<()> {
        let job = self.job(key)?;
        let Job::Held { request, .. } = &*job else {
            return Err(Refusal::State);
        };
        *job = Job::Declined(request.clone(), why);
        Ok(())
    }

    /// The core takes responsibility, under its own rules, and gets the work.
    /// This succeeds once for each request, and only after the approval. Later
    /// acts still need the permissions this app always asks for.
    pub fn accept(&mut self, key: &Key) -> Result<Request> {
        let job = self.job(key)?;
        let Job::Held { request, approved } = &*job else {
            return Err(Refusal::State);
        };
        if !approved {
            return Err(Refusal::NotApproved);
        }
        let request = request.clone();
        let work = Working {
            main: true,
            children: BTreeSet::new(),
            stopping: false,
            checking: false,
        };
        *job = Job::Working(request.clone(), work);
        Ok(request)
    }

    /// Call this before a child starts. After a stop, none may start.
    pub fn child_started(&mut self, key: &Key, child: &str) -> Result<()> {
        let work = self.working(key)?;
        if work.stopping {
            return Err(Refusal::Stopping);
        }
        if work.checking || !work.main {
            return Err(Refusal::State);
        }
        if !work.children.insert(child.into()) {
            return Err(Refusal::ReusedId);
        }
        Ok(())
    }

    /// Call this once the child has really exited, not when told to.
    pub fn child_ended(&mut self, key: &Key, child: &str) -> Result<()> {
        if !self.working(key)?.children.remove(child) {
            return Err(Refusal::NoSuchWork);
        }
        self.settle(key)
    }

    /// The accepted work has really exited without a result, after a stop or a
    /// restart. Work that runs to its end, even to a failure, calls `finish`.
    pub fn main_ended(&mut self, key: &Key) -> Result<()> {
        let work = self.working(key)?;
        if !work.stopping && !work.checking {
            return Err(Refusal::State);
        }
        work.main = false;
        self.settle(key)
    }

    fn settle(&mut self, key: &Key) -> Result<()> {
        let job = self.job(key)?;
        if let Job::Working(request, work) = &*job
            && !work.main
            && work.children.is_empty()
        {
            *job = Job::Stopped(request.clone());
        }
        Ok(())
    }

    /// Everything has ended and there is a result. A stop wins over a result.
    pub fn finish(&mut self, key: &Key, report: Report) -> Result<()> {
        report.check()?;
        let job = self.job(key)?;
        let Job::Working(request, work) = &*job else {
            return Err(Refusal::State);
        };
        if work.stopping {
            return Err(Refusal::Stopping);
        }
        if !work.children.is_empty() {
            return Err(Refusal::StillWorking);
        }
        *job = Job::Finished(request.clone(), Box::new(report));
        Ok(())
    }

    /// The receiving app's own person stops the work.
    pub fn stop(&mut self, key: &Key) -> Result<()> {
        stop(self.job(key)?);
        Ok(())
    }

    /// Work to end now, with what is still open in each.
    pub fn to_stop(&self) -> Vec<(Key, &Working)> {
        self.open().filter(|(_, work)| work.stopping).collect()
    }

    /// Work from before a restart. Find out what became of it. It must not be
    /// started again, since it may have acted already.
    pub fn to_check(&self) -> Vec<(Key, &Working)> {
        self.open().filter(|(_, work)| work.checking).collect()
    }

    fn open(&self) -> impl Iterator<Item = (Key, &Working)> {
        self.jobs.iter().flat_map(|(app, jobs)| {
            jobs.iter().filter_map(|(id, job)| match job {
                Job::Working(_, work) => {
                    let (app, id) = (app.clone(), id.clone());
                    Some((Key { app, id }, work))
                }
                _ => None,
            })
        })
    }
}

fn stop(job: &mut Job) {
    match job {
        Job::Held { request, .. } => *job = Job::Stopped(request.clone()),
        Job::Working(_, work) => work.stopping = true,
        Job::NeverReceived | Job::Declined(..) | Job::Stopped(_) | Job::Finished(..) => {}
    }
}
