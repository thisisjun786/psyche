// SPDX-License-Identifier: AGPL-3.0-only
//! Pull requests: what a branch changes, what was found about its exact commit,
//! and the merge that only takes that commit.
use super::{
    Caller, ChangedTest, Forge, ForgeError, Issue,
    area::{Area, branch_name, commit_at, line, tip},
    changed_tests, command, git, history, invalid,
    issues::{add, no_item, one, settle},
    output,
};
use serde::Serialize;
use std::path::Path;
use tokio_postgres::{Client, GenericClient};

type Result<T> = std::result::Result<T, ForgeError>;

/// In the list of required checks, the decision of a reviewer.
pub(super) const APPROVAL: &str = "approval";
/// A longer file is data and no test that somebody wrote.
const LONGEST: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Check {
    pub name: String,
    pub passed: bool,
    /// Why it failed, or where its report is.
    pub detail: String,
    /// Who reported it. Empty for the built-in ones.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub by: String,
}

/// A decision about one exact commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Verdict {
    pub reviewer: String,
    pub approved: bool,
    pub note: String,
    pub commit: String,
    /// Whether the branch is still at that commit.
    pub current: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Pull {
    #[serde(flatten)]
    pub issue: Issue,
    pub branch: String,
    pub base: String,
    /// The issues that close when it merges.
    pub closes: Vec<i64>,
    /// The commit that a review or a merge has to name.
    pub head: Option<String>,
    pub merge_commit: Option<String>,
    pub checks: Vec<Check>,
    pub verdicts: Vec<Verdict>,
    pub changed_tests: Vec<ChangedTest>,
    /// Why it cannot merge now. Empty when it can.
    pub blockers: Vec<String>,
}

/// The proof of a merge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Landed {
    pub number: i64,
    pub head: String,
    pub merge_commit: String,
}

struct Row {
    branch: String,
    base: String,
    closes: Vec<i64>,
    merged: Option<(String, String)>,
}

async fn row(db: &impl GenericClient, repo: &str, number: i64) -> Result<Row> {
    let sql = "SELECT branch,base,closes,merged_head,merge_commit FROM psyche_forge.pulls
        WHERE repository=$1 AND number=$2";
    let row = db.query_opt(sql, &[&repo, &number]).await?;
    let row = row.ok_or_else(|| ForgeError::Missing(format!("pull request {repo}#{number}")))?;
    let merged: (Option<String>, Option<String>) = (row.try_get(3)?, row.try_get(4)?);
    Ok(Row {
        branch: row.try_get(0)?,
        base: row.try_get(1)?,
        closes: row.try_get(2)?,
        merged: merged.0.zip(merged.1),
    })
}

/// Whether the caller opened this pull request or pushed some of what it changes.
async fn own(
    db: &impl GenericClient,
    area: &Area,
    about: &Row,
    number: i64,
    commit: &str,
    caller: &Caller,
) -> Result<bool> {
    let repo = &area.about.name;
    let issue = one(db, repo, number).await?;
    if issue.is_some_and(|issue| issue.author == caller.name) {
        return Ok(true);
    }
    let base = match &about.merged {
        Some((_, merge)) => commit_at(&area.dir, &format!("{merge}^1")),
        None => tip(&area.dir, &about.base),
    };
    let mut args = vec!["rev-list", commit];
    if let Some(base) = &base {
        args.extend(["--not", base]);
    }
    let list = git(&area.dir, &args, b"")?;
    let list = String::from_utf8_lossy(&list);
    let changes: Vec<&str> = list.lines().collect();
    let sql = "SELECT EXISTS (SELECT FROM psyche_forge.pushes
        WHERE repository=$1 AND pusher=$2 AND commit=ANY($3))";
    let row = db.query_one(sql, &[repo, &caller.name, &changes]).await?;
    Ok(row.try_get(0)?)
}

/// The built-in checks. They run afresh on every look, so they always speak of
/// the base as it is now. Also the files of the merge, if there is one. Git
/// writes those into `objects`.
fn machine(dir: &Path, objects: &Path, pull: &Row, head: &str) -> (Vec<Check>, Option<String>) {
    let mut checks = Vec::new();
    let mut check = |name: &str, red: Option<String>| {
        let passed = red.is_none();
        checks.push(Check {
            name: name.into(),
            passed,
            detail: red.unwrap_or_default(),
            by: String::new(),
        });
        passed
    };
    let at = tip(dir, &pull.branch);
    let gone = format!("there is no branch {}", pull.branch);
    let red = match at {
        None => Some(gone),
        Some(at) if at != head => Some(format!("the branch is at {at} now")),
        Some(_) => None,
    };
    if !check("pushed", red) {
        return (checks, None);
    }
    let Some(base) = tip(dir, &pull.base) else {
        check("changes", Some(format!("there is no branch {}", pull.base)));
        return (checks, None);
    };
    let added = line(dir, &["rev-list", "--count", &format!("{base}..{head}")]);
    let none = added.is_none_or(|added| added == "0");
    let red = none.then(|| format!("the branch adds no commit to {}", pull.base));
    if !check("changes", red) {
        return (checks, None);
    }
    // Branches that share no commit are judged like any other.
    let mut merge = command(dir);
    merge
        .env("GIT_OBJECT_DIRECTORY", objects)
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", dir.join("objects"))
        .args(["merge-tree", "--write-tree", "--allow-unrelated-histories"])
        .args([&base, head]);
    let tree = output(merge, b"").ok();
    let tree = tree.and_then(|id| Some(history::oid(&id).ok()?.to_owned()));
    let red = tree
        .is_none()
        .then(|| format!("conflicts with {}", pull.base));
    check("merges", red);
    (checks, tree)
}

fn source(dir: &Path, commit: &str, path: &str) -> Option<String> {
    let bytes = git(dir, &["cat-file", "blob", &format!("{commit}:{path}")], b"").ok()?;
    let text = bytes.len() <= LONGEST && !bytes.contains(&0);
    text.then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// Where the branch left the base, or the base itself if they share nothing.
fn since(dir: &Path, base: &str, head: &str) -> String {
    line(dir, &["merge-base", base, head]).unwrap_or_else(|| base.to_owned())
}

fn tests_of(dir: &Path, base: &str, head: &str, words: &str) -> Vec<ChangedTest> {
    let since = since(dir, base, head);
    let args = [
        "diff",
        "--no-renames",
        "--name-status",
        "-z",
        "--diff-filter=DM",
    ];
    let Ok(list) = git(dir, &[&args[..], &[&since, head]].concat(), b"") else {
        return Vec::new();
    };
    let list = String::from_utf8_lossy(&list).into_owned();
    let mut parts = list.split_terminator('\0');
    let mut found = Vec::new();
    while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
        if !changed_tests::is_test_source(path) {
            continue;
        }
        let Some(before) = source(dir, &since, path) else {
            continue;
        };
        let after = match status {
            "D" => Some(String::new()),
            _ => source(dir, head, path),
        };
        if let Some(after) = after {
            found.extend(changed_tests::diff_file(path, &before, &after, Some(words)));
        }
    }
    found
}

impl Forge {
    /// Propose a branch. One that is already proposed keeps its number, so
    /// asking again after a lost answer makes no second one.
    #[expect(
        clippy::too_many_arguments,
        reason = "each one is a separate fact about the proposal"
    )]
    pub async fn open_pull(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        branch: &str,
        base: Option<&str>,
        title: &str,
        body: &str,
        closes: &[i64],
    ) -> Result<i64> {
        caller.may_see(repo)?;
        if caller.branch.as_ref().is_some_and(|only| only != branch) {
            return Err(ForgeError::Forbidden("this branch"));
        }
        let area = self.area(db, repo).await?;
        let base = base.unwrap_or(&area.about.trunk);
        for name in [branch, base] {
            branch_name(name)?;
            tip(&area.dir, name).ok_or_else(|| ForgeError::Missing(format!("branch {name}")))?;
        }
        if branch == base {
            let why = "a pull request needs two branches";
            return Err(ForgeError::Invalid(why.into()));
        }
        for number in closes {
            if self.issue(db, repo, *number).await?.pull {
                let why = format!("{repo}#{number} is a pull request, not an issue");
                return Err(ForgeError::Invalid(why));
            }
        }
        let tx = db.transaction().await?;
        // Take the number first. That waits for anybody who proposes the same.
        let number = add(&tx, caller, repo, true, title, body, None).await?;
        let same = "SELECT number FROM psyche_forge.pulls JOIN psyche_forge.items
            USING (repository, number)
            WHERE repository=$1 AND branch=$2 AND base=$3 AND state='open'";
        if let Some(row) = tx.query_opt(same, &[&repo, &branch, &base]).await? {
            return Ok(row.try_get(0)?);
        }
        tx.execute(
            "INSERT INTO psyche_forge.pulls(repository,number,branch,base,closes)
             VALUES ($1,$2,$3,$4,$5)",
            &[&repo, &number, &branch, &base, &closes],
        )
        .await?;
        tx.commit().await?;
        Ok(number)
    }

    /// A pull request as it stands: its checks, its reviews and what is missing.
    pub async fn pull(&self, db: &mut Client, repo: &str, number: i64) -> Result<Pull> {
        let area = self.area(db, repo).await?;
        // A folder that others copy from gets no new objects.
        let scratch = self.scratch()?;
        let (pull, _) = self.look(&*db, &area, &scratch.0, number).await?;
        Ok(pull)
    }

    async fn look(
        &self,
        db: &impl GenericClient,
        area: &Area,
        objects: &Path,
        number: i64,
    ) -> Result<(Pull, Option<String>)> {
        let repo = &area.about.name;
        let about = row(db, repo, number).await?;
        let issue = one(db, repo, number).await?;
        let issue = issue.ok_or_else(|| no_item(repo, number))?;
        let (dir, body) = (&area.dir, issue.body.as_str());
        let head = match &about.merged {
            Some((head, _)) => Some(head.clone()),
            None => tip(dir, &about.branch),
        };
        let mut pull = Pull {
            branch: about.branch.clone(),
            base: about.base.clone(),
            closes: about.closes.clone(),
            merge_commit: about.merged.as_ref().map(|(_, merge)| merge.clone()),
            head,
            checks: Vec::new(),
            verdicts: Vec::new(),
            changed_tests: Vec::new(),
            blockers: Vec::new(),
            issue: issue.clone(),
        };
        let sql = "SELECT reviewer,approved,note,commit FROM psyche_forge.verdicts
            WHERE repository=$1 AND number=$2 ORDER BY made, reviewer";
        for row in db.query(sql, &[repo, &number]).await? {
            let commit: String = row.try_get(3)?;
            pull.verdicts.push(Verdict {
                reviewer: row.try_get(0)?,
                approved: row.try_get(1)?,
                note: row.try_get(2)?,
                current: pull.head.as_ref() == Some(&commit),
                commit,
            });
        }
        let mut tree = None;
        if let Some(head) = &pull.head {
            if about.merged.is_none() {
                (pull.checks, tree) = machine(dir, objects, &about, head);
            }
            let sql = "SELECT name,passed,detail,reporter FROM psyche_forge.checks
                WHERE repository=$1 AND commit=$2 ORDER BY name";
            for row in db.query(sql, &[repo, head]).await? {
                pull.checks.push(Check {
                    name: row.try_get(0)?,
                    passed: row.try_get(1)?,
                    detail: row.try_get(2)?,
                    by: row.try_get(3)?,
                });
            }
            let base = match &pull.merge_commit {
                Some(merge) => commit_at(dir, &format!("{merge}^1")),
                None => tip(dir, &about.base),
            };
            if let Some(base) = base {
                pull.changed_tests = tests_of(dir, &base, head, body);
            }
        }
        if pull.issue.state != "merged" {
            pull.blockers = blockers(&pull, &area.about.required);
        }
        Ok((pull, tree))
    }

    /// What the branch changes since it left the base.
    pub async fn diff(&self, db: &mut Client, repo: &str, number: i64) -> Result<String> {
        let area = self.area(db, repo).await?;
        let pull = row(&*db, repo, number).await?;
        let gone = || ForgeError::Missing(format!("branch {}", pull.branch));
        let head = match &pull.merged {
            Some((head, _)) => Some(head.clone()),
            None => tip(&area.dir, &pull.branch),
        };
        let head = &head.ok_or_else(gone)?;
        let base = match &pull.merged {
            Some((_, merge)) => commit_at(&area.dir, &format!("{merge}^1")),
            None => tip(&area.dir, &pull.base),
        };
        let since = since(&area.dir, &base.ok_or_else(gone)?, head);
        let args = ["diff", "--no-ext-diff", "--no-textconv", &since, head, "--"];
        let diff = git(&area.dir, &args, b"")?;
        Ok(String::from_utf8_lossy(&diff).into_owned())
    }

    /// Note what a program found about one commit. A later run replaces it.
    /// Like every fact a merge looks at, it waits for a merge that has begun.
    #[expect(
        clippy::too_many_arguments,
        reason = "each one is a separate fact about the result"
    )]
    pub async fn record_check(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        commit: &str,
        name: &str,
        passed: bool,
        detail: &str,
    ) -> Result<()> {
        caller.may_see(repo)?;
        if name.trim().is_empty() || ["pushed", "changes", "merges", APPROVAL].contains(&name) {
            let why = format!("{name:?} cannot be the name of a reported check");
            return Err(ForgeError::Invalid(why));
        }
        let area = self.area(db, repo).await?;
        let commit = exact(&area, commit)?;
        db.execute(
            "INSERT INTO psyche_forge.checks(repository,commit,name,passed,detail,reporter)
             SELECT name,$2,$3,$4,$5,$6 FROM psyche_forge.repositories
                 WHERE name=$1 FOR KEY SHARE
             ON CONFLICT (repository,commit,name) DO UPDATE SET passed=excluded.passed,
                 detail=excluded.detail, reporter=excluded.reporter, made=now()",
            &[&repo, &commit, &name, &passed, &detail, &caller.name],
        )
        .await?;
        Ok(())
    }

    /// Drop a result that is being found again. A merge that has begun lands
    /// first. Once this returns, no other counts on the result.
    pub async fn drop_check(
        &self,
        db: &Client,
        repo: &str,
        commit: &str,
        name: &str,
    ) -> Result<()> {
        let sql = "DELETE FROM psyche_forge.checks WHERE commit=$2 AND name=$3 AND repository=
            (SELECT name FROM psyche_forge.repositories WHERE name=$1 FOR KEY SHARE)";
        db.execute(sql, &[&repo, &commit, &name]).await?;
        Ok(())
    }

    /// Approve the commit that the reviewer has looked at, or ask for changes. Only
    /// an owner approves a change that the reviewer proposed or pushed.
    #[expect(
        clippy::too_many_arguments,
        reason = "each one is a separate fact about the review"
    )]
    pub async fn review(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        number: i64,
        commit: &str,
        approved: bool,
        note: &str,
    ) -> Result<()> {
        caller.may_decide(repo)?;
        let area = self.area(db, repo).await?;
        let about = row(&*db, repo, number).await?;
        let commit = exact(&area, commit)?;
        let head = tip(&area.dir, &about.branch);
        if about.merged.is_none() && head.as_ref() != Some(&commit) {
            return Err(moved(&about.branch, head));
        }
        if approved && !caller.owner && own(&*db, &area, &about, number, &commit, caller).await? {
            let why = "somebody else has to approve this change, because you proposed or pushed it";
            return Err(ForgeError::Conflict(why.into()));
        }
        db.execute(
            "INSERT INTO psyche_forge.verdicts(repository,number,commit,reviewer,approved,note)
             SELECT name,$2,$3,$4,$5,$6 FROM psyche_forge.repositories
                 WHERE name=$1 FOR KEY SHARE
             ON CONFLICT (repository,number,commit,reviewer) DO UPDATE SET
                 approved=excluded.approved, note=excluded.note, made=now()",
            &[&repo, &number, &commit, &caller.name, &approved, &note],
        )
        .await?;
        Ok(())
    }

    /// Merge the named commit, if nothing blocks it. Asking again after a lost
    /// answer returns the same proof.
    pub async fn merge(
        &self,
        db: &mut Client,
        caller: &Caller,
        repo: &str,
        number: i64,
        commit: &str,
    ) -> Result<Landed> {
        caller.may_decide(repo)?;
        let tx = db.transaction().await?;
        let (area, next) = self.change(&tx, repo).await?;
        let commit = exact(&area, commit)?;
        let objects = next.dir.join("objects");
        let (pull, tree) = self.look(&tx, &area, &objects, number).await?;
        if pull.head.as_ref() != Some(&commit) {
            return Err(moved(&pull.branch, pull.head));
        }
        if let Some(merge_commit) = pull.merge_commit {
            return Ok(Landed {
                number,
                head: commit,
                merge_commit,
            });
        }
        if !pull.blockers.is_empty() {
            let why = format!("cannot merge yet: {}", pull.blockers.join("; "));
            return Err(ForgeError::Conflict(why));
        }
        let base = tip(&area.dir, &pull.base).ok_or_else(invalid)?;
        let tree = tree.ok_or_else(invalid)?;
        let message = format!(
            "Merge #{number}: {}\n\n{}",
            pull.issue.title, pull.issue.body
        );
        let mut make = command(&next.dir);
        make.env("GIT_AUTHOR_NAME", super::files::author(&caller.name))
            .args(["commit-tree", &tree, "-p", &base, "-p", &commit, "-F", "-"]);
        let merge = output(make, message.trim_end().as_bytes())?;
        let merge = history::oid(&merge)?.to_owned();
        let name = format!("refs/heads/{}", pull.base);
        git(&next.dir, &["update-ref", &name, &merge, &base], b"")?;
        tx.execute(
            "UPDATE psyche_forge.pulls SET merged_head=$3, merge_commit=$4
             WHERE repository=$1 AND number=$2",
            &[&repo, &number, &commit, &merge],
        )
        .await?;
        settle(&tx, repo, number, "merged").await?;
        for issue in &pull.closes {
            settle(&tx, repo, *issue, "closed").await?;
        }
        self.land(tx, &area, next).await?;
        Ok(Landed {
            number,
            head: commit,
            merge_commit: merge,
        })
    }
}

/// A merge, a review and a check name the whole commit, never a branch.
fn exact(area: &Area, commit: &str) -> Result<String> {
    let whole = commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit());
    let found = whole.then(|| commit_at(&area.dir, commit)).flatten();
    found.ok_or_else(|| {
        ForgeError::Invalid(format!("{commit:?} is not the full ID of a commit here"))
    })
}

fn moved(branch: &str, head: Option<String>) -> ForgeError {
    ForgeError::Conflict(match head {
        Some(head) => format!("{branch} is at {head} now; look at that commit first"),
        None => format!("there is no branch {branch} any more"),
    })
}

fn blockers(pull: &Pull, required: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    if pull.issue.state == "closed" {
        found.push("it is closed".to_owned());
    }
    let Some(_) = &pull.head else {
        found.push(format!("there is no branch {}", pull.branch));
        return found;
    };
    for check in pull.checks.iter().filter(|check| !check.passed) {
        found.push(format!("{} failed: {}", check.name, check.detail));
    }
    for name in required {
        if name != APPROVAL && !pull.checks.iter().any(|check| check.name == *name) {
            found.push(format!("{name} has not run on this commit"));
        }
    }
    let now: Vec<_> = pull.verdicts.iter().filter(|v| v.current).collect();
    for verdict in now.iter().filter(|v| !v.approved) {
        found.push(format!("{} asked for changes", verdict.reviewer));
    }
    // Passed checks are enough, unless the owner of the repository asks for more.
    if required.iter().any(|name| name == APPROVAL) && !now.iter().any(|v| v.approved) {
        found.push("nobody has approved this commit".into());
    }
    found
}
