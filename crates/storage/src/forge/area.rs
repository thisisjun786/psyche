// SPDX-License-Identifier: AGPL-3.0-only
//! What a repository is for, and how a change to it becomes the one that counts.
use super::pulls::APPROVAL;
use super::{
    Caller, Forge, ForgeError, Halt, Scratch, durable, git, invalid, name, path, publish, refs,
    start,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tokio_postgres::{Client, GenericClient, Transaction};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ForgeError>;

/// A backup that began before a change still reads the folder that was replaced.
const KEPT: Duration = Duration::from_hours(24);
/// Git looks into every pack, and each push brings one.
const PACKS: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A program. Its trunk moves by merges, or by the owner.
    Code,
    /// Files that people and agents work on together.
    Desk,
    /// What runs leave behind.
    Runs,
    /// What was handed over and has no place yet.
    Inbox,
    /// Long documents. Each version can be found again from what was learned.
    Research,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Desk => "desk",
            Self::Runs => "runs",
            Self::Inbox => "inbox",
            Self::Research => "research",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::Code,
            Self::Desk,
            Self::Runs,
            Self::Inbox,
            Self::Research,
        ]
        .into_iter()
        .find(|kind| kind.name() == text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Repository {
    pub name: String,
    pub kind: Kind,
    pub trunk: String,
    /// The checks a merge needs besides the built-in ones.
    pub required: Vec<String>,
    /// The repository on another host that this one is kept in step with.
    pub outside: Option<String>,
}

/// A repository as it is right now.
pub(super) struct Area {
    pub about: Repository,
    pub id: Uuid,
    pub dir: PathBuf,
}

/// A folder that takes the place of an area's, unless it is dropped first.
pub(super) struct Successor {
    id: Uuid,
    pub dir: PathBuf,
    kept: bool,
}

impl Drop for Successor {
    fn drop(&mut self) {
        if !self.kept {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Run what waits for Git beside the program's other work. Dropping this ends
/// the Git that runs, and no other starts after it.
pub(super) async fn aside<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    struct Stop(Halt);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.stop();
        }
    }
    let halt = Halt::default();
    let _stop = Stop(halt.clone());
    let done = tokio::task::spawn_blocking(move || halt.over(work)).await;
    done.map_err(std::io::Error::from)?
}

#[cfg(test)]
#[tokio::test]
async fn giving_up_ends_the_git_that_runs() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join("pipe");
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let (ended, end) = tokio::sync::oneshot::channel();
    let (began, begin) = tokio::sync::oneshot::channel();
    let at = dir.path().to_owned();
    let work = tokio::spawn(aside(move || {
        began.send(()).unwrap();
        // Nobody ever writes to the pipe.
        let waited = git(&at, &["hash-object", "--no-filters", "pipe"], b"");
        let after = git(&at, &["version"], b"");
        ended.send(waited.is_err() && after.is_err()).unwrap();
        Ok(())
    }));
    begin.await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    work.abort();
    let end = tokio::time::timeout(Duration::from_secs(10), end).await;
    assert!(end.expect("Git went on").unwrap());
    assert!(
        aside(move || Ok(git(dir.path(), &["version"], b"")?))
            .await
            .is_ok()
    );
}

/// One line that Git prints, or `None` when it finds nothing.
pub(super) fn line(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git(dir, args, b"").ok()?;
    let text = String::from_utf8(out).ok()?;
    let text = text.trim_end_matches('\n');
    (!text.is_empty()).then(|| text.to_owned())
}

pub(super) fn commit_at(dir: &Path, revision: &str) -> Option<String> {
    if revision.starts_with('-') {
        return None;
    }
    let commit = format!("{revision}^{{commit}}");
    line(
        dir,
        &[
            "rev-parse",
            "--quiet",
            "--verify",
            "--end-of-options",
            &commit,
        ],
    )
}

pub(super) fn tip(dir: &Path, branch: &str) -> Option<String> {
    commit_at(dir, &format!("refs/heads/{branch}"))
}

/// The rules of `git check-ref-format`.
pub(super) fn branch_name(value: &str) -> Result<()> {
    let bad = |part: &str| part.is_empty() || part.starts_with('.') || part.ends_with(".lock");
    let odd = |c: char| c.is_control() || " ~^:?*[\\".contains(c);
    if value.len() > 200
        || value.starts_with('-')
        || value.ends_with('.')
        || value == "@"
        || value.contains("..")
        || value.contains("@{")
        || value.contains(odd)
        || value.split('/').any(bad)
    {
        let why = format!("{value:?} is not a name for a branch");
        return Err(ForgeError::Invalid(why));
    }
    Ok(())
}

const AREA: &str = "SELECT r.name, r.generation, r.refs, coalesce(a.kind,'code'),
    coalesce(a.trunk,'main'), coalesce(a.required,'{}'), a.outside
    FROM psyche_forge.repositories r LEFT JOIN psyche_forge.areas a ON a.repository=r.name";

fn about(row: &tokio_postgres::Row) -> Result<Repository> {
    Ok(Repository {
        name: row.try_get(0)?,
        kind: Kind::parse(row.try_get(3)?).ok_or_else(invalid)?,
        trunk: row.try_get(4)?,
        required: row.try_get(5)?,
        outside: row.try_get(6)?,
    })
}

impl Forge {
    /// The repositories every installation has: a desk, what runs leave behind,
    /// an inbox and the research documents.
    pub async fn furnish(&self, db: &mut Client) -> Result<()> {
        for kind in [Kind::Desk, Kind::Runs, Kind::Inbox, Kind::Research] {
            match self.create(db, kind.name(), kind, None).await {
                Ok(()) | Err(ForgeError::Conflict(_)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Start an empty repository, or one with the branches and tags of `from`.
    pub async fn create(
        &self,
        db: &mut Client,
        repo: &str,
        kind: Kind,
        from: Option<&str>,
    ) -> Result<()> {
        name(repo).map_err(|_| ForgeError::Invalid(format!("{repo:?} is not a name")))?;
        let taken = || ForgeError::Conflict(format!("{repo} is there already"));
        let there = "SELECT FROM psyche_forge.repositories WHERE name=$1";
        if db.query_opt(there, &[&repo]).await?.is_some() {
            return Err(taken());
        }
        fs::create_dir_all(&self.root)?;
        let next = self.reserve()?;
        let (dir, source) = (next.dir.clone(), from.map(ToOwned::to_owned));
        let trunk = aside(move || {
            let Some(source) = source else {
                start(&dir)?;
                return Ok("main".to_owned());
            };
            copy_in(&source, &dir)
        })
        .await?;
        if let Some(folder) = from.map(Path::new).filter(|from| from.is_dir()) {
            // They also stay there, as that folder can still push them elsewhere.
            self.bring(repo, folder).await?;
        }
        let tx = db.transaction().await?;
        durable(&next.dir)?;
        let made = tx
            .execute(
                "INSERT INTO psyche_forge.repositories VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
                &[&repo, &next.id, &refs(&next.dir)?],
            )
            .await?;
        if made == 0 {
            return Err(taken());
        }
        tx.execute(
            "INSERT INTO psyche_forge.areas(repository,kind,trunk) VALUES ($1,$2,$3)",
            &[&repo, &kind.name(), &trunk],
        )
        .await?;
        let area = self.find(&tx, repo, false).await?;
        self.hold(repo, &next.dir).await?;
        if from.is_some() {
            super::versions::record(&tx, &area, None, &next.dir).await?;
        }
        self.commit(tx, next, None).await
    }

    pub async fn repositories(&self, db: &Client) -> Result<Vec<Repository>> {
        let rows = db.query(&format!("{AREA} ORDER BY r.name"), &[]).await?;
        rows.iter().map(about).collect()
    }

    pub async fn repository(&self, db: &Client, repo: &str) -> Result<Repository> {
        let sql = format!("{AREA} WHERE r.name=$1");
        let row = db.query_opt(&sql, &[&repo]).await?;
        about(&row.ok_or_else(|| missing(repo))?)
    }

    /// Which checks besides the built-in ones have to pass before a merge. The name
    /// `approval` asks for a reviewer who approved the commit. None does by default.
    /// Only an owner takes that one back.
    pub async fn require(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        checks: &[String],
    ) -> Result<()> {
        caller.may_decide(repo)?;
        let tx = db.transaction().await?;
        // What is asked now must not change before the new list is saved.
        let asked = self.find(&tx, repo, true).await?.about.required;
        let approval = |list: &[String]| list.iter().any(|name| name == APPROVAL);
        if !caller.owner && approval(&asked) && !approval(checks) {
            return Err(ForgeError::Forbidden("merges without an approval here"));
        }
        self.keep(&tx, repo, "required", &checks).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Note who brought this commit and the ones before it that no branch had yet.
    /// An owner may approve anything, so only the others count.
    pub(super) async fn pushed(
        &self,
        tx: &Transaction<'_>,
        caller: &Caller,
        (before, after): (&Area, &Path),
        commit: &str,
    ) -> Result<()> {
        if caller.owner {
            return Ok(());
        }
        let had = ["for-each-ref", "--format=^%(objectname)", "refs/heads"];
        let mut asked = git(&before.dir, &had, b"")?;
        asked.extend_from_slice(commit.as_bytes());
        asked.push(b'\n');
        let new = git(after, &["rev-list", "--stdin"], &asked)?;
        let new = String::from_utf8_lossy(&new);
        let new: Vec<&str> = new.lines().collect();
        let sql = "INSERT INTO psyche_forge.pushes SELECT $1, unnest($2::text[]), $3
            ON CONFLICT DO NOTHING";
        tx.execute(sql, &[&before.about.name, &new, &caller.name])
            .await?;
        Ok(())
    }

    /// Remember the repository on another host, or forget it.
    pub async fn link(&self, db: &Client, repo: &str, outside: Option<&str>) -> Result<()> {
        self.keep(db, repo, "outside", &outside).await
    }

    async fn keep(
        &self,
        db: &impl GenericClient,
        repo: &str,
        column: &str,
        value: &(dyn tokio_postgres::types::ToSql + Sync),
    ) -> Result<()> {
        let sql = format!(
            "INSERT INTO psyche_forge.areas(repository,kind,trunk,{column})
             SELECT name,'code','main',$2 FROM psyche_forge.repositories WHERE name=$1
                 FOR KEY SHARE
             ON CONFLICT (repository) DO UPDATE SET {column}=excluded.{column}"
        );
        match db.execute(&sql, &[&repo, value]).await? {
            0 => Err(missing(repo)),
            _ => Ok(()),
        }
    }

    fn reserve(&self) -> Result<Successor> {
        let id = Uuid::new_v4();
        let dir = std::path::absolute(self.root.join(id.to_string()))?;
        Ok(Successor {
            id,
            dir,
            kept: false,
        })
    }

    async fn find(&self, db: &impl GenericClient, repo: &str, change: bool) -> Result<Area> {
        if change {
            // Changes to one repository wait for each other, in any program. What
            // they look at is read after the wait, or it could be out of date.
            let lock = "SELECT FROM psyche_forge.repositories WHERE name=$1 FOR UPDATE";
            db.query_opt(lock, &[&repo]).await?;
        }
        let sql = format!("{AREA} WHERE r.name=$1");
        let row = db.query_opt(&sql, &[&repo]).await?;
        let row = row.ok_or_else(|| missing(repo))?;
        let id: Uuid = row.try_get(1)?;
        let dir = self.root.join(id.to_string());
        Ok(Area {
            about: about(&row)?,
            id,
            dir,
        })
    }

    /// The repository to read from.
    pub(super) async fn area(&self, db: &Client, repo: &str) -> Result<Area> {
        self.find(db, repo, false).await
    }

    /// Lock the repository for a change and make the folder to make it in.
    pub(super) async fn change(
        &self,
        tx: &Transaction<'_>,
        repo: &str,
    ) -> Result<(Area, Successor)> {
        let area = self.find(tx, repo, true).await?;
        let next = self.reserve()?;
        let (from, to) = (area.dir.clone(), next.dir.clone());
        aside(move || {
            // The objects are links to the same files, so a large history is
            // not copied.
            let args = ["clone", "--quiet", "--bare", "--local", "--", "."];
            git(&from, &[&args[..], &[path(&to)?]].concat(), b"")?;
            git(&to, &["config", "--unset-all", "remote.origin.url"], b"")?;
            let packs = fs::read_dir(to.join("objects/pack"))?;
            if packs.count() > 2 * PACKS || loose(&to) > 20 * PACKS {
                // Keep what no branch reaches: an open page can still ask for it.
                git(&to, &["repack", "-a", "-d", "-k", "--quiet"], b"")?;
                git(&to, &["prune-packed", "--quiet"], b"")?;
            }
            Ok(())
        })
        .await?;
        Ok((area, next))
    }

    /// Make the successor the repository, together with what `tx` holds.
    pub(super) async fn land(
        &self,
        tx: Transaction<'_>,
        area: &Area,
        next: Successor,
    ) -> Result<()> {
        self.hold(&area.about.name, &next.dir).await?;
        publish(&tx, area.id, next.id, &next.dir).await?;
        let before = tip(&area.dir, &area.about.trunk);
        super::versions::record(&tx, area, before.as_deref(), &next.dir).await?;
        self.commit(tx, next, Some(area)).await
    }

    /// Note the documents of a change that was published another way.
    pub(super) async fn note(&self, tx: &Transaction<'_>, repo: &str, old: Uuid) -> Result<()> {
        let area = self.find(tx, repo, false).await?;
        let before = tip(&self.root.join(old.to_string()), &area.about.trunk);
        super::versions::record(tx, &area, before.as_deref(), &area.dir).await
    }

    async fn commit(
        &self,
        tx: Transaction<'_>,
        mut next: Successor,
        old: Option<&Area>,
    ) -> Result<()> {
        // From here on PostgreSQL decides whether the folder counts. If its
        // answer is lost, the folder has to be there. A sweep removes it later.
        next.kept = true;
        if let Some(old) = old {
            fs::File::open(&old.dir)?.set_modified(SystemTime::now())?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Remove folders that were replaced more than a day ago.
    pub async fn sweep(&self, db: &Client) -> Result<()> {
        if !self.root.try_exists()? {
            return Ok(());
        }
        let now = SystemTime::now();
        let mut old = Vec::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let id = name.strip_prefix(".stage-").unwrap_or(name);
            let Ok(id) = Uuid::parse_str(id) else {
                continue;
            };
            let changed = entry.metadata()?.modified()?;
            if now.duration_since(changed).is_ok_and(|age| age > KEPT) {
                old.push((id, entry.path()));
            }
        }
        for (id, dir) in old {
            let used = "SELECT FROM psyche_forge.repositories WHERE generation=$1";
            if db.query_opt(used, &[&id]).await?.is_none() {
                fs::remove_dir_all(dir)?;
            }
        }
        Ok(())
    }

    pub(super) fn scratch(&self) -> Result<Scratch> {
        fs::create_dir_all(&self.root)?;
        Ok(Scratch::new(&self.root)?)
    }
}

pub(super) fn missing(repo: &str) -> ForgeError {
    ForgeError::Missing(format!("repository {repo}"))
}

fn loose(dir: &Path) -> usize {
    let text = line(dir, &["count-objects"]).unwrap_or_default();
    let count = text.split(' ').next().and_then(|n| n.parse().ok());
    count.unwrap_or(0)
}

/// Copy a repository from a folder or an address, with its tags. Its trunk is
/// the branch it is at.
fn copy_in(source: &str, dir: &Path) -> Result<String> {
    let unreadable = |why: &str| ForgeError::Invalid(format!("{source} {why}"));
    let parent = dir.parent().ok_or_else(invalid)?;
    let source_path = Path::new(source);
    let from = match source_path.is_dir() {
        true => path(&source_path.canonicalize()?)?.to_owned(),
        false => source.to_owned(),
    };
    let args = ["clone", "--quiet", "--bare", "--no-local", "--"];
    git(parent, &[&args[..], &[&from, path(dir)?]].concat(), b"")
        .map_err(|_| unreadable("is not a repository that can be read from here"))?;
    git(dir, &["config", "--unset-all", "remote.origin.url"], b"")?;
    let trunk = line(dir, &["symbolic-ref", "--short", "HEAD"])
        .filter(|trunk| tip(dir, trunk).is_some())
        .ok_or_else(|| unreadable("has no commit on its branch"))?;
    if line(dir, &["rev-parse", "--show-object-format"]).as_deref() != Some("sha1") {
        return Err(unreadable("does not name its commits by SHA-1"));
    }
    if line(dir, &["rev-parse", "--is-shallow-repository"]).as_deref() == Some("true") {
        return Err(unreadable("has only a part of its history"));
    }
    Ok(trunk)
}

#[cfg(test)]
#[test]
fn a_branch_is_named_as_git_allows() {
    for good in ["main", "feature/one", "t3/a-b_c.1", "한글", "a@b"] {
        assert!(branch_name(good).is_ok(), "{good}");
    }
    for bad in [
        "", "-x", "a..b", "/a", "a/", "a//b", ".a", "a/.b", "a.lock", "a b", "a~1", "a^", "a:b",
        "@", "a@{1}", "a\\b", "a\n", "a.",
    ] {
        assert!(branch_name(bad).is_err(), "{bad}");
    }
}
