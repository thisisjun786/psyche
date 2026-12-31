// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

pub(super) fn id(row: &Row, i: usize) -> Result<u64, Unsure> {
    u64::try_from(row.get::<_, i64>(i)).map_err(unsure)
}

impl PgView {
    // Return both cursors even for an empty answer, in the same snapshot.
    pub(super) async fn inspect(
        &self,
        o: &Owner,
        r: Inspection,
        query: &str,
        extra: &[Param<'_>],
    ) -> Result<Vec<Row>, Unsure> {
        let owner = self.key(o);
        let cutoff = r.known_by.map(|t| t.0).unwrap_or(i64::MAX);
        let limit = i64::try_from(r.limit)
            .unwrap_or(i64::MAX - 1)
            .min(i64::MAX - 1);
        let mut args: Vec<Param<'_>> = vec![&owner, &cutoff, &limit];
        args.extend_from_slice(extra);
        let sql = format!(
            "SELECT coalesce(m.record,0),coalesce(m.withdrawal,0),q.*
            FROM (VALUES ($1::text)) account(name)
            LEFT JOIN psyche_atropos.marks m ON m.owner=account.name
            LEFT JOIN (SELECT row_number() OVER () AS pos,answer.* FROM ({query}) answer) q ON true
            ORDER BY q.pos"
        );
        let mut rows = self.rows(&sql, &args).await?;
        let first = rows
            .first()
            .ok_or_else(|| unsure("missing view snapshot"))?;
        r.check(write::mark(first)?)?;
        if first.get::<_, Option<i64>>(2).is_none() {
            rows.clear();
        }
        Ok(rows)
    }

    pub(super) async fn distances(
        &self,
        o: &Owner,
        w: Walk<'_>,
        at: Moment,
        steps: u8,
        r: Inspection,
    ) -> Result<Vec<(String, u8)>, Unsure> {
        let steps = i32::from(steps);
        let rows = match w {
            Walk::Inside(place, p) => {
                self.inspect(
                    o,
                    r,
                    include_str!("inside.sql"),
                    &[&at.0, &steps, &place, &p, &r.fiction],
                )
                .await?
            }
            Walk::Near(a) => {
                self.inspect(
                    o,
                    r,
                    include_str!("walk.sql"),
                    &[&at.0, &steps, &a, &None::<&str>, &r.fiction],
                )
                .await?
            }
            Walk::Path(a, b) => {
                self.inspect(
                    o,
                    r,
                    include_str!("walk.sql"),
                    &[&at.0, &steps, &a, &Some(b), &r.fiction],
                )
                .await?
            }
        };
        rows.iter()
            .map(|row| {
                Ok((
                    row.get(3),
                    u8::try_from(row.get::<_, i32>(4)).map_err(unsure)?,
                ))
            })
            .collect()
    }

    pub(super) async fn impact(&self, o: &Owner, s: &Ref, r: Inspection) -> Result<Impact, Unsure> {
        let rows = self
            .inspect(o, r, include_str!("impact.sql"), &[&s.id])
            .await?;
        if rows.len() > r.limit {
            return Err(unsure("impact exceeds limit"));
        }
        let mut impact = Impact::default();
        for row in rows {
            if row.get::<_, bool>(5) {
                let seq = id(&row, 3)?;
                impact.fall.push(seq);
                if row.get::<_, bool>(4) {
                    impact.redraw.push(seq);
                }
            }
        }
        Ok(impact)
    }
}
