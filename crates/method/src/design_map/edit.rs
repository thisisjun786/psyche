//! Edits that keep the feed and the cards in step. Each returns a new checked
//! map. The host reviews it, writes both files and commits them.
use serde_json::{Value, json};

use super::{Checkout, Decision, DecisionKind, DesignMap, Error, Proof, typed};
use crate::kit::{Assembly, Check, Evidence};

fn pretty(value: &Value) -> String {
    format!("{value:#}\n")
}

/// A feed title may be longer than the name of a card's decision line.
fn line_name(title: &str) -> String {
    let max = super::check::MAX_LINE_NAME;
    if title.encode_utf16().count() <= max {
        return title.into();
    }
    let mut length = 1; // the ellipsis
    let kept: String = title
        .chars()
        .take_while(|c| {
            length += c.len_utf16();
            length <= max
        })
        .collect();
    format!("{}…", kept.trim_end())
}

fn card<'a>(map: &'a mut Value, id: &str) -> Result<&'a mut Value, Error> {
    map["items"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .find(|item| item["id"] == id)
        .ok_or_else(|| Error::UnknownItem(id.into()))
}

impl DesignMap {
    /// The new text of `.design-map/map.json`.
    #[must_use]
    pub fn map_json(&self) -> String {
        pretty(&self.raw_map)
    }

    /// The new text of `.design-map/decisions.json`.
    #[must_use]
    pub fn decisions_json(&self) -> String {
        pretty(&self.raw_feed)
    }

    /// Both files after recording `entry`, in the order to write them. If the
    /// host stops after the first, the checkout still loads and repeating
    /// [`Self::record`] completes it. A gate must reach its cards first, since
    /// an aligned card under an open gate is refused. A decision that settles
    /// a gate must reach the feed first for the same reason.
    #[must_use]
    pub fn writes(&self, entry: &Decision) -> [(&'static str, String); 2] {
        let mut files = [
            (super::FEED, self.decisions_json()),
            (super::MAP, self.map_json()),
        ];
        if entry.kind == DecisionKind::Gate {
            files.reverse();
        }
        files
    }

    /// Record what a dialogue settled, in the feed and on every card it names.
    ///
    /// A gate marks its cards as needing dialogue. A decision with the ID of
    /// an open gate settles that gate and must cover all of its cards.
    /// `aligned` states that the owner finished the dialogue on these cards.
    /// The feed keeps recording order, so a settled gate moves to its end.
    ///
    /// Recording the same decision again only completes cards an interrupted
    /// write left behind. It never restores a line that a later decision
    /// overturned. Write the result in the order [`Self::writes`] gives.
    pub fn record(
        &self,
        checkout: &dyn Checkout,
        entry: &Decision,
        aligned: bool,
    ) -> Result<Self, Error> {
        let gate = entry.kind == DecisionKind::Gate;
        if entry.item_ids.is_empty() {
            return Err(Error::Invalid("decision without a card"));
        }
        if gate && aligned {
            return Err(Error::Invalid("alignment on an open gate"));
        }
        let (mut map, mut feed) = (self.raw_map.clone(), self.raw_feed.clone());
        let value = json!(entry);
        let entries = feed["entries"]
            .as_array_mut()
            .ok_or(Error::Invalid("decision feed"))?;
        let mut later: &[Decision] = &[];
        match self.decisions.iter().position(|d| d.id == entry.id) {
            None => entries.push(value),
            Some(at) if self.decisions[at] == *entry => later = &self.decisions[at + 1..],
            Some(at) => {
                let old = &self.decisions[at];
                let covered = old.item_ids.iter().all(|id| entry.item_ids.contains(id));
                if old.kind != DecisionKind::Gate || gate || !covered {
                    return Err(Error::Recorded(entry.id.clone()));
                }
                entries.remove(at);
                entries.push(value);
            }
        }
        for id in &entry.item_ids {
            let card = card(&mut map, id)?;
            if gate {
                card["dialogue"] = json!("needed");
                continue;
            }
            if aligned {
                card["dialogue"] = json!("aligned");
            }
            let overturned = later
                .iter()
                .any(|d| d.was.as_ref() == Some(&entry.now) && d.item_ids.contains(id));
            if overturned {
                continue;
            }
            if card["decision_lines"].is_null() {
                card["decision_lines"] = json!([]);
            }
            let lines = card["decision_lines"]
                .as_array_mut()
                .ok_or(Error::Invalid("decision lines"))?;
            let line = json!({"name": line_name(&entry.title), "line": entry.now});
            if lines.contains(&line) {
                continue;
            }
            // A changed decision replaces the line it overturns.
            let old = entry.was.as_ref();
            match old.and_then(|was| lines.iter().position(|l| l["line"] == **was)) {
                Some(at) => lines[at] = line,
                None => lines.push(line),
            }
        }
        Self::checked(map, feed, self.raw_evidence.clone(), checkout)
    }

    /// Note the issue the host opened for an aligned card.
    pub fn link_issue(
        &self,
        checkout: &dyn Checkout,
        id: &str,
        number: u64,
    ) -> Result<Self, Error> {
        let issues = &self.aligned(id)?.issues;
        if issues.contains(&number) {
            return Ok(self.clone());
        }
        let mut map = self.raw_map.clone();
        let numbers: Vec<_> = issues.iter().chain([&number]).collect();
        card(&mut map, id)?["issues"] = json!(numbers);
        Self::checked(
            map,
            self.raw_feed.clone(),
            self.raw_evidence.clone(),
            checkout,
        )
    }

    /// The checks a work kit must require for this card. Name the kit after
    /// the card so evidence for one card never completes another.
    pub fn checks(&self, id: &str) -> Result<Vec<Check<'_>>, Error> {
        let item = self.item(id)?;
        Ok(item
            .done_when
            .iter()
            .map(|c| Check::KitJudgment(c))
            .collect())
    }

    /// Mark a card verified once every `done_when` check passed in this run.
    /// `remaining` states a known limit. Without it the old gap is dropped.
    pub fn verify(
        &self,
        checkout: &dyn Checkout,
        id: &str,
        run: &Assembly<'_>,
        evidence: &Evidence<'_>,
        proof: &Proof,
        remaining: Option<&str>,
    ) -> Result<Self, Error> {
        self.aligned(id)?;
        let required = self.checks(id)?;
        if run.kit.id != id
            || !required
                .iter()
                .all(|check| run.kit.required.contains(check))
            || !run.blockers(evidence).is_empty()
        {
            return Err(Error::Unverified(id.into()));
        }
        let mut map = self.raw_map.clone();
        let card = card(&mut map, id)?;
        card["status"] = json!("verified");
        card["proof"] = json!(proof);
        match remaining {
            Some(limit) => card["current_gap"] = json!(limit),
            None => {
                if let Some(card) = card.as_object_mut() {
                    card.shift_remove("current_gap");
                }
            }
        }
        Self::checked(
            map,
            self.raw_feed.clone(),
            self.raw_evidence.clone(),
            checkout,
        )
    }
}

impl Decision {
    /// Read one feed entry. [`DesignMap::record`] checks its contents.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let value = serde_json::from_str(text).map_err(|e| Error::Json("decision".into(), e))?;
        typed(&value, "decision")
    }
}
