//! Short plain-text views for a terminal and for an agent's context.
use super::{DecisionKind, DesignMap, Dialogue, Status};

/// Enough to act on. A long map stays readable and cheap to load.
const MAX_CARDS: usize = 12;

fn capped(all: &[String]) -> (&[String], String) {
    let shown = all.len().min(MAX_CARDS);
    let rest = match all.len() - shown {
        0 => String::new(),
        n => format!("and {n} more"),
    };
    (&all[..shown], rest)
}

impl DesignMap {
    fn undecided(&self) -> Vec<String> {
        let items = self.map.items.iter();
        items
            .filter(|item| self.dialogue(item) == Dialogue::Needed)
            .map(|item| item.id.clone())
            .collect()
    }

    /// Card counts, open gates and the cards that are not verified yet.
    #[must_use]
    pub fn overview(&self) -> String {
        let counts: Vec<_> = Status::ALL
            .iter()
            .rev()
            .map(|status| {
                format!(
                    "{} {}",
                    status.word().replace('_', " "),
                    self.count(None, *status)
                )
            })
            .collect();
        let mut out = vec![format!(
            "Design map: {} ({} cards)\n{}",
            self.map.project.name,
            self.map.items.len(),
            counts.join(", ")
        )];
        let mut list = |title: &str, all: &[String]| {
            let (shown, rest) = capped(all);
            if !shown.is_empty() {
                out.push(format!("\n{title} ({}):", all.len()));
                out.extend(shown.iter().map(|line| format!("  {line}")));
                out.extend((!rest.is_empty()).then(|| format!("  {rest}")));
            }
        };
        let gates: Vec<_> = self
            .decisions
            .iter()
            .filter(|d| d.kind == DecisionKind::Gate)
            .map(|d| format!("{}: {} ({})", d.id, d.title, d.item_ids.join(", ")))
            .collect();
        list("Open gates", &gates);
        let open: Vec<_> = self
            .map
            .items
            .iter()
            .filter(|item| item.status != Status::Verified)
            .map(|item| {
                let waits = match self.dialogue(item) {
                    Dialogue::Needed => ", needs dialogue",
                    Dialogue::Aligned => "",
                };
                let status = item.status.word().replace('_', " ");
                format!("{} ({status}{waits}): {}", item.id, item.title)
            })
            .collect();
        list("Not verified", &open);
        out.join("\n")
    }

    /// What an agent has to know before it writes code here. It names only
    /// IDs and counts. The cards themselves are read when work needs them.
    #[must_use]
    pub fn guide(&self) -> String {
        let mut text = format!(
            "This folder has a design map in .design-map/ with {} cards, {} of them verified. \
             Before you build something a card covers, find the card in .design-map/map.json. \
             Say how your change meets its must_keep and done_when lines and avoids its \
             not_enough lines.",
            self.map.items.len(),
            self.count(None, Status::Verified),
        );
        let waiting = self.undecided();
        if !waiting.is_empty() {
            let (shown, rest) = capped(&waiting);
            let rest = if rest.is_empty() {
                rest
            } else {
                format!(" {rest}")
            };
            text.push_str(&format!(
                " These cards still need their owner's decision, so do not build them yet: {}{rest}.",
                shown.join(", ")
            ));
        }
        text
    }
}
