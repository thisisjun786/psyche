// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

impl Day<'_> {
    fn ticks(&self) -> &[(Seq, Verdict)] {
        self.life.today.get(&self.who.id).map_or(&[], |t| &t.ticks)
    }

    pub(super) fn bedtime(&self, remembered: &[&String]) -> Value {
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
        // What they put up lately, so that nobody says the same thing twice.
        let posted: Vec<_> = self
            .shown_posts(&post::posted(self.life, id))
            .map(|(_, p)| json!({"at":p.at,"text":p.text}))
            .collect();
        json!({"posted":posted,"ticks":ticks,"meetings":today.map_or(&[][..],|t|&t.meetings),
            "told":today.map_or(&[][..],|t|&t.told),"matters":matters,
            "agent":id,"known":known::brief(self.setting, self.life, id),"remembered":remembered})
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
        let matters = bond::moves(&answer["matters"]);
        sleep.matters = bond::admit(self.life, &self.who.id, &[], matters);
        if sleep.summary.is_none()
            && sleep.post.is_none()
            && sleep.went.is_empty()
            && sleep.matters.is_empty()
        {
            return Err(unusable());
        }
        Ok(Body::Sleep(sleep))
    }
}
