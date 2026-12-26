// SPDX-License-Identifier: MIT
use super::*;

fn shift(v: &Value) -> Option<Shift> {
    let because: Vec<Seq> = serde_json::from_value(v["because"].clone()).ok()?;
    if because.is_empty() {
        return None;
    }
    Some(Shift {
        toward: v["toward"].as_str()?.into(),
        way: serde_json::from_value(v["way"].clone()).ok()?,
        because: because.into_iter().map(Cause::Record).collect(),
        note: text(&v["note"])?,
    })
}

fn matter(v: &Value) -> Option<MatterMove> {
    match v["move"].as_str()? {
        "open" => Some(MatterMove::Open {
            toward: v["toward"].as_str()?.into(),
            text: text(&v["text"])?,
        }),
        "settle" => Some(MatterMove::Settle {
            matter: v["matter"].as_str()?.into(),
        }),
        _ => None,
    }
}

impl Day<'_> {
    fn ticks(&self) -> &[(Seq, Verdict)] {
        self.life.today.get(&self.who.id).map_or(&[], |t| &t.ticks)
    }

    pub(super) fn bedtime(&self) -> Value {
        let id = &self.who.id;
        let today = self.life.today.get(id);
        let history = self.life.known.get(id).map_or(&[][..], Vec::as_slice);
        let ticks: Vec<_> = self
            .ticks()
            .iter()
            .map(|(seq, v)| {
                let present: Vec<_> = history
                    .iter()
                    .find(|k| k.seq == *seq && k.how == How::TookPart)
                    .into_iter()
                    .flat_map(|k| &k.with)
                    .filter(|a| !v.missed.contains(a))
                    .collect();
                json!({"tick":seq,"at":v.attempt.at,"place":v.attempt.place,"what":v.attempt.what,
                "result":v.result,"present":present,"missed":v.missed})
            })
            .collect();
        let matters: Vec<_> = self
            .life
            .matters
            .iter()
            .filter(|(_, m)| m.of == *id && m.settled.is_none())
            .map(|(key, m)| json!({"id":key,"toward":m.toward,"text":m.text}))
            .collect();
        json!({"ticks":ticks,"meetings":today.map_or(&[][..],|t|&t.meetings),
            "told":today.map_or(&[][..],|t|&t.told),"matters":matters})
    }

    pub(super) fn reflect(&self, answer: &Value) -> Result<Body, WorkerError> {
        let mut sleep = self.sleep();
        let mut ticks: BTreeSet<_> = self
            .ticks()
            .iter()
            .filter(|(_, v)| v.result == Outcome::Went)
            .map(|(seq, _)| *seq)
            .collect();
        sleep.went = items(answer, "went")
            .iter()
            .filter_map(|v| {
                let tick = v["tick"].as_u64()?;
                let text = text(&v["text"])?;
                ticks.remove(&tick).then_some(Went { tick, text })
            })
            .collect();
        sleep.summary = text(&answer["summary"]);
        sleep.post = text(&answer["post"]);
        let shifts = items(answer, "shifts").iter().filter_map(shift).collect();
        let matters = items(answer, "matters").iter().filter_map(matter).collect();
        (sleep.shifts, sleep.matters) = bond::admit(self.life, &self.who.id, &[], shifts, matters);
        if sleep.summary.is_none()
            && sleep.post.is_none()
            && sleep.went.is_empty()
            && sleep.shifts.is_empty()
            && sleep.matters.is_empty()
        {
            return Err(unusable());
        }
        Ok(Body::Sleep(sleep))
    }
}
