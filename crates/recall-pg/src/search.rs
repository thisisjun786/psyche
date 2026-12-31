// SPDX-License-Identifier: AGPL-3.0-only
use super::{Hit, Item, Owner, Param, PgView, Scope, Span, Unsure, unsure};
use psys_cognition::mind::ports::Edition;

pub(super) enum Path {
    Meaning,
    Words,
    Links,
    Time,
}

impl Path {
    fn statements(self) -> (Option<&'static str>, &'static str) {
        match self {
            Self::Meaning => (
                Some(include_str!("live_meaning.sql")),
                include_str!("meaning.sql"),
            ),
            Self::Words => (None, include_str!("words.sql")),
            Self::Links => (None, include_str!("links.sql")),
            Self::Time => (
                Some(include_str!("live_time.sql")),
                include_str!("time.sql"),
            ),
        }
    }
}

pub(super) fn bounds(span: Span) -> Option<(i64, i64)> {
    let start = span.from.map_or(i64::MIN, |t| t.0);
    let last = match span.to {
        Some(end) => end.0.checked_sub(1)?,
        None => i64::MAX,
    };
    (start <= last).then_some((start, last))
}

impl PgView {
    pub(super) async fn search(
        &self,
        owner: &Owner,
        scope: Scope,
        limit: usize,
        path: Path,
        extra: &[Param<'_>],
    ) -> Result<Vec<Hit>, Unsure> {
        let scope = Scope {
            edition: scope.edition.filter(|_| !scope.stated),
            ..scope
        };
        let Some((start, last)) = bounds(scope.within.unwrap_or_default()) else {
            return Ok(vec![]);
        };
        if limit == 0 {
            return Ok(vec![]);
        }
        let k = i64::try_from(limit).unwrap_or(i64::MAX);
        let owner = self.key(owner);
        let cutoff = scope.known_by.map(|t| t.0);
        let within = scope.within.is_some();
        let historical = matches!(path, Path::Meaning)
            && !scope.replaced
            && !scope.stated
            && !within
            && scope.edition.is_none();
        let (live, general) = path.statements();
        let rows = if historical && let Some(at) = cutoff {
            let mut args: Vec<Param<'_>> = vec![&owner, &k, &at];
            args.extend_from_slice(extra);
            self.rows(include_str!("known_meaning.sql"), &args).await?
        } else if let Some(sql) = live.filter(|_| scope == Scope::default()) {
            let mut args: Vec<Param<'_>> = vec![&owner, &k];
            args.extend_from_slice(extra);
            self.rows(sql, &args).await?
        } else {
            let history = scope.replaced && scope.edition.is_none() && !scope.stated;
            let include_old = history || scope.stated || scope.edition == Some(Edition::Approved);
            let mut args: Vec<Param<'_>> =
                vec![&owner, &cutoff, &include_old, &within, &start, &last, &k];
            args.extend_from_slice(extra);
            // Only a visible superseded claim can have a verdict-clipped interval.
            let source = if history {
                include_str!("versions.sql")
            } else if scope.stated {
                // An ended claim without dates has an open start, not a point.
                "WITH RECURSIVE effective AS NOT MATERIALIZED (
                    SELECT d.*,CASE WHEN starts IS NULL AND ends IS NULL AND closed_at IS NOT NULL
                        THEN 9223372036854775807 ELSE ends END AS stop
                    FROM psyche_atropos.docs d
                    WHERE owner=$1 AND NOT fallen AND ($2::bigint IS NULL OR known<=$2)
                      AND ($3::boolean OR replaced_at IS NULL OR replaced_at>$2)
                 )"
            } else {
                "WITH RECURSIVE effective AS NOT MATERIALIZED (
                    SELECT d.*,ends AS stop FROM psyche_atropos.docs d
                    WHERE owner=$1 AND NOT fallen AND ($2::bigint IS NULL OR known<=$2)
                      AND ($3::boolean OR replaced_at IS NULL OR replaced_at>$2)
                 )"
            };
            let selection = match scope.edition {
                None => ", visible AS NOT MATERIALIZED (SELECT * FROM scoped) ",
                Some(Edition::Latest) => {
                    ", visible AS NOT MATERIALIZED (
                    SELECT * FROM scoped d WHERE body->>'revision_state' IS NOT NULL
                      AND (cardinality(undecided)=0 OR NOT EXISTS (
                          SELECT FROM psyche_atropos.edges e WHERE e.owner=$1 AND e.kind='undecided'
                            AND d.ref IN (e.old_ref,e.new_ref) AND ($2 IS NULL OR e.known<=$2)
                            AND CASE WHEN e.old_ref=d.ref THEN e.new_ref ELSE e.old_ref END
                                NOT IN (SELECT psyche_atropos.restricted($1,false))
                      ))) "
                }
                Some(Edition::Approved) => include_str!("approved.sql"),
            };
            let sql = [source, include_str!("scope.sql"), selection, general].concat();
            self.rows(&sql, &args).await?
        };
        rows.iter()
            .map(|r| {
                let item = match r.get::<_, Option<i64>>(0) {
                    Some(n) => Item::Claim(n.try_into().map_err(unsure)?),
                    None => Item::Said(serde_json::from_value(r.get(1)).map_err(unsure)?),
                };
                Ok(Hit {
                    item,
                    score: r.get(2),
                })
            })
            .collect()
    }
}
