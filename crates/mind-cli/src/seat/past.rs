// SPDX-License-Identifier: AGPL-3.0-only
use super::Seat;
use crate::ledger::Ledger;
use psyche_cognition::mind::claim::Moment;
use psyche_outlets::{
    At, BoxFuture, Owner,
    commit::Unsure,
    outlets::SourceRef,
    past::{By, Line, Past, Stretch, What},
};

const PREFIX: &str = "stretch:";

// Count from the earliest representable Moment so Past's unsigned clock
// preserves both ordering and the full range of imported timestamps.
pub(super) const EPOCH: Moment = Moment(i64::MIN);

fn at(millis: i64) -> At {
    At(millis.abs_diff(EPOCH.0))
}

// Deletion loses the session label and can roll max(added) back. Advance
// every session's high word on withdrawal, even when the last line goes.
fn revision(withdrawal: i64, added: i64) -> anyhow::Result<u64> {
    let epoch = u64::from(u32::try_from(withdrawal)?);
    Ok((epoch << 32) | u64::from(u32::try_from(added)?))
}

pub(super) fn stretches(ledger: &Ledger) -> anyhow::Result<Vec<(SourceRef, At)>> {
    let mut query = ledger.db.prepare(
        "SELECT session, max(at), (SELECT coalesce(max(n),0) FROM fallen), max(added)
         FROM sources GROUP BY session ORDER BY max(at), min(rowid)",
    )?;
    query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
            ))
        })?
        .map(|row| {
            let (session, millis, withdrawal, added) = row?;
            let source = SourceRef {
                id: format!("{PREFIX}{session}"),
                revision: revision(withdrawal, added)?,
            };
            Ok((source, at(millis)))
        })
        .collect()
}

fn load(ledger: &Ledger, source: &SourceRef) -> anyhow::Result<Option<Stretch>> {
    let Some(session) = source.id.strip_prefix(PREFIX) else {
        return Ok(None);
    };
    let (withdrawal, added): (i64, Option<i64>) = ledger.db.query_row(
        "SELECT (SELECT coalesce(max(n),0) FROM fallen), max(added)
         FROM sources WHERE session=?1",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let Some(added) = added else {
        return Ok(None);
    };
    if revision(withdrawal, added)? != source.revision {
        return Ok(None);
    }
    let mut query = ledger.db.prepare(
        "SELECT id, at, coalesce(speaker,''), text, id IN person_lines, utc_offset_min
         FROM sources WHERE session=?1 ORDER BY place",
    )?;
    let lines = query
        .query_map([session], |row| {
            Ok(Line {
                utc_offset_min: row.get(5)?,
                of: None,
                source: SourceRef {
                    id: row.get(0)?,
                    revision: 1,
                },
                at: at(row.get(1)?),
                what: What::Said {
                    by: if row.get(4)? {
                        By::Person
                    } else {
                        By::Other(row.get(2)?)
                    },
                    text: row.get(3)?,
                },
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Some(Stretch {
        source: source.clone(),
        session: session.to_owned(),
        lines,
    }))
}

impl Past for Seat {
    fn ended<'a>(
        &'a self,
        owner: &'a Owner,
    ) -> BoxFuture<'a, Result<Vec<(SourceRef, At)>, Unsure>> {
        Box::pin(async move {
            if owner != &self.owner {
                return Ok(Vec::new());
            }
            let ledger = self.lock()?;
            stretches(&ledger).map_err(|e| Unsure(e.to_string()))
        })
    }

    fn stretch<'a>(
        &'a self,
        owner: &'a Owner,
        source: &'a SourceRef,
    ) -> BoxFuture<'a, Result<Option<Stretch>, Unsure>> {
        Box::pin(async move {
            if owner != &self.owner {
                return Ok(None);
            }
            let ledger = self.lock()?;
            load(&ledger, source).map_err(|e| Unsure(e.to_string()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn withdrawing_an_append_never_revives_an_old_revision() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut ledger = Ledger::open(dir.path(), "x")?;
        ledger.stage(
            br#"{"session":"a/b","id":"1","speaker":null,"at":"2025-01-01T00:00:00Z","text":"first"}"#
                .as_slice(),
        )?;
        let original = stretches(&ledger)?.remove(0).0;
        ledger.stage(
            br#"{"session":"a/b","id":"2","speaker":"M","at":"2025-01-02T00:00:00Z","text":"second"}"#
                .as_slice(),
        )?;
        let appended = stretches(&ledger)?.remove(0).0;
        assert_eq!(original.id, appended.id);
        assert!(load(&ledger, &original)?.is_none());

        ledger.forget("2")?;
        let current = stretches(&ledger)?.remove(0).0;
        assert_eq!(current.id, original.id);
        assert!(current.revision > appended.revision && appended.revision > original.revision);
        assert!(load(&ledger, &appended)?.is_none());
        let stretch = load(&ledger, &current)?.unwrap();
        assert_eq!(stretch.session, "a/b");
        assert_eq!(stretch.lines.len(), 1);
        assert_eq!(
            stretch.lines[0].what,
            What::Said {
                by: By::Other(String::new()),
                text: "first".into(),
            }
        );
        Ok(())
    }
}
