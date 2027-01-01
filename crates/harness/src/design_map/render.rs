//! Briefs, the item list and the committed summary, byte for byte as the
//! pinned toolkit writes them.
use std::collections::BTreeSet;
use std::fmt::Write;

use super::labels as l;
use super::{DecisionKind, DesignMap, Dialogue, Error, Group, Item, Kind, Status, Tier};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Issue,
    /// Adds the gate an implementer answers before writing code.
    Agent,
}

struct Row {
    id: Option<String>,
    name: String,
    note: Option<String>,
    verified: usize,
    total: usize,
}

fn codes(items: &[String]) -> String {
    items
        .iter()
        .map(|item| format!("`{item}`"))
        .collect::<Vec<_>>()
        .join(", ")
}
fn or(text: String, empty: &str) -> String {
    if text.is_empty() { empty.into() } else { text }
}
fn cell(text: &str) -> String {
    text.replace('|', "\\|")
        .replace("\r\n", " ")
        .replace('\n', " ")
}

impl DesignMap {
    pub(super) fn heading(&self, item: &Item) -> String {
        let engine = self.map.engines.iter().find(|e| e.id == item.engine);
        let name = engine.map_or(&item.engine, |e| &e.name);
        format!("[{name} · {}] {}", item.tier.word(), item.title)
    }

    fn release(&self, item: &Item) -> Option<String> {
        let id = item.milestone.as_ref()?;
        let Some(milestone) = self.map.milestones.iter().flatten().find(|m| m.id == *id) else {
            return Some(id.clone());
        };
        let mut text = milestone.title();
        if milestone.id != milestone.label {
            write!(text, " (`{id}`)").expect("write to string");
        }
        if let Some(note) = &milestone.note {
            write!(text, " — {note}").expect("write to string");
        }
        Some(text)
    }

    /// Everything a card asks for: scope, criteria, decisions and evidence.
    pub fn brief(&self, id: &str, format: Format) -> Result<String, Error> {
        let item = self.item(id)?;
        let dialogue = self.dialogue(item);
        let field = |name: &str, value: String| format!("- **{name}:** {value}");
        let adrs: Vec<_> = item.adrs.iter().map(|n| format!("ADR {n}")).collect();
        let issues: Vec<_> = item.issues.iter().map(|n| format!("#{n}")).collect();
        let mut out = vec![
            format!("# {}", self.heading(item)),
            String::new(),
            field("ID", format!("`{id}` ({})", item.kind.label())),
            field(
                l::DIALOGUE,
                format!("{} (`{}`)", dialogue.label(), dialogue.word()),
            ),
            field(
                l::CODE_STATUS,
                format!("{} (`{}`)", item.status.label(), item.status.word()),
            ),
            field(l::PRIORITY, item.tier.label().into()),
        ];
        out.extend(self.release(item).map(|text| field(l::MILESTONE, text)));
        out.extend([
            field(l::TARGET, format!("`{}`", item.target_repo)),
            field(l::ADRS, or(adrs.join(", "), "-")),
            field(l::REFS, or(item.refs.join(", "), "-")),
            field(l::ISSUES, or(issues.join(", "), l::NO_ISSUE)),
        ]);
        if let Some(proof) = &item.proof {
            out.push(field(
                l::PROOF,
                format!(
                    "`{}` ({}) — {}",
                    proof.commit, proof.checked_at, proof.evidence
                ),
            ));
        }
        if dialogue == Dialogue::Needed {
            out.extend(["", "> [!WARNING]", l::WARNING].map(String::from));
        }
        let mut section = |title: &str, body: Vec<String>| {
            out.extend([String::new(), title.into(), String::new()]);
            out.extend(body);
        };
        section(l::SCENE, vec![item.scene.clone()]);
        if let Some(gap) = &item.current_gap {
            section(l::GAP, vec![gap.clone()]);
        }
        let bullets = |mark: &str, items: &[String]| {
            items
                .iter()
                .map(|x| format!("- {mark}{x}"))
                .collect::<Vec<_>>()
        };
        section(l::MUST_KEEP, bullets("", &item.must_keep));
        section(l::NOT_ENOUGH, bullets("❌ ", &item.not_enough));
        section(
            l::SCOPE,
            vec![
                field(l::LIVE, codes(&item.live_paths)),
                field(l::IGNORE, or(codes(&item.ignore_paths), l::NONE)),
            ],
        );
        let linked = self.linked(item);
        if !linked.is_empty() {
            let line = |d: &super::Linked<'_>| {
                let gate = match d.entry {
                    Some(e) if e.kind == DecisionKind::Gate => format!("[{}] ", l::GATE),
                    _ => String::new(),
                };
                let date = d
                    .entry
                    .map(|e| format!("[{}] ", e.date))
                    .unwrap_or_default();
                format!("- **{gate}{date}{}:** {}", d.name, d.line)
            };
            section(l::DECISIONS, linked.iter().map(line).collect());
        }
        if !item.evidence.is_empty() {
            let mut body = vec![l::READ_EVIDENCE.into(), String::new()];
            for id in &item.evidence {
                let file = &self.evidence[id];
                body.push(format!(
                    "### `{id}` ({} · {} · {})",
                    file.source, file.kind, file.date
                ));
                let finding = Some(file.finding.clone());
                for (name, value) in [
                    (l::FINDING, &finding),
                    (l::TAKEAWAY, &file.takeaway),
                    (l::AVOID, &file.avoid),
                    (l::QUESTION, &file.question),
                    (l::LIMIT, &file.limit),
                    (l::SOURCE, &file.url),
                ] {
                    body.extend(value.clone().map(|value| field(name, value)));
                }
                body.push(String::new());
            }
            section(l::EVIDENCE, body);
        }
        if format == Format::Agent {
            section(
                l::PRE_CODE[0],
                l::PRE_CODE[2..].iter().map(|&s| s.into()).collect(),
            );
        }
        section("## Done when", bullets("[ ] ", &item.done_when));
        out.push(String::new());
        let mut text = out.join("\n");
        while text.contains("\n\n\n") {
            text = text.replace("\n\n\n", "\n\n");
        }
        Ok(text)
    }

    pub(super) fn count(&self, tier: Option<Tier>, status: Status) -> usize {
        let items = self.map.items.iter();
        items
            .filter(|i| i.status == status && tier.is_none_or(|t| i.tier == t))
            .count()
    }

    fn waiting(&self) -> usize {
        let items = self.map.items.iter();
        items
            .filter(|i| self.dialogue(i) == Dialogue::Needed)
            .count()
    }

    /// One line per card, for picking an ID.
    #[must_use]
    pub fn list(&self) -> String {
        let kinds = |kind| self.map.items.iter().filter(|i| i.kind == kind).count();
        let mut out = format!(
            "[{}] 총 {}건 (모듈 {} · {} {}) · {} {}",
            self.map.project.name,
            self.map.items.len(),
            kinds(Kind::Mechanism),
            l::PILLAR,
            kinds(Kind::Pillar),
            l::NEEDED,
            self.waiting()
        );
        for &status in Status::ALL {
            write!(out, " · {} {}", status.label(), self.count(None, status))
                .expect("write to string");
        }
        for item in &self.map.items {
            write!(
                out,
                "\n{} | {:7} | {:11} | {:9} | {:32} | {}",
                item.tier.word(),
                self.dialogue(item).word(),
                item.status.word(),
                item.kind.word(),
                item.id,
                item.title
            )
            .expect("write to string");
        }
        out
    }

    /// Progress per declared milestone, or per version when none is declared.
    fn milestones(&self) -> Vec<Row> {
        let row = |id: Option<&String>, name: String, note| Row {
            id: id.cloned(),
            name,
            note,
            verified: 0,
            total: 0,
        };
        let mut rows: Vec<Row> = match &self.map.milestones {
            Some(all) => all
                .iter()
                .map(|m| row(Some(&m.id), m.title(), m.note.clone()))
                .collect(),
            None => {
                let mut seen = BTreeSet::new();
                let ids = self.map.items.iter().filter_map(|i| i.milestone.as_ref());
                ids.filter(|id| seen.insert(*id))
                    .map(|id| row(Some(id), id.clone(), None))
                    .collect()
            }
        };
        if rows.is_empty() {
            return rows;
        }
        for item in &self.map.items {
            let at = rows.iter().position(|r| r.id == item.milestone);
            let at = at.unwrap_or_else(|| {
                rows.push(row(None, "Unassigned".into(), None));
                rows.len() - 1
            });
            rows[at].total += 1;
            rows[at].verified += usize::from(item.status == Status::Verified);
        }
        rows
    }

    /// The summary committed beside the map.
    #[must_use]
    pub fn summary(&self) -> String {
        let project = &self.map.project;
        let totals: Vec<_> = Status::ALL
            .iter()
            .map(|&s| format!("{} {}", s.label(), self.count(None, s)))
            .collect();
        // The check admits a single value for each of these policy fields.
        let mut out = vec![
            "<!-- Generated by design-map build --write-doc. Do not edit manually. -->".into(),
            format!("# {} Design Map", project.name),
            String::new(),
            format!("- **Repository:** `{}`", project.repo),
            "- **Policy:** ADR `constitutional-only` · Long spec docs `forbidden` · Verified proof `required`".into(),
            format!(
                "- **Totals:** {} items — {} {} · {}",
                self.map.items.len(),
                l::NEEDED,
                self.waiting(),
                totals.join(" · ")
            ),
            String::new(),
            "## Status by Tier".into(),
            String::new(),
            "| Tier | Shallow | In Progress | Planned | Verified | Total |".into(),
            "| --- | ---: | ---: | ---: | ---: | ---: |".into(),
        ];
        for &tier in Tier::ALL {
            let counts: Vec<_> = Status::ALL
                .iter()
                .map(|&s| self.count(Some(tier), s))
                .collect();
            let cells: Vec<_> = counts.iter().map(usize::to_string).collect();
            out.push(format!(
                "| {} | {} | {} |",
                tier.word(),
                cells.join(" | "),
                counts.iter().sum::<usize>()
            ));
        }
        let milestones = self.milestones();
        if !milestones.is_empty() {
            out.extend(
                [
                    "",
                    "## Status by Milestone",
                    "",
                    "| Milestone | Verified / Total | Remaining | Note |",
                    "| --- | ---: | ---: | --- |",
                ]
                .map(String::from),
            );
            out.extend(milestones.iter().map(|m| {
                format!(
                    "| {} | {} / {} | {} | {} |",
                    cell(&m.name),
                    m.verified,
                    m.total,
                    m.total - m.verified,
                    cell(m.note.as_deref().unwrap_or_default())
                )
            }));
        }
        out.extend(["", "## Modules & Pillars"].map(String::from));
        for group in [Group::Module, Group::Pillar] {
            for engine in self.map.engines.iter().filter(|e| e.group == group) {
                self.engine(engine, &milestones, &mut out);
            }
        }
        self.feed(&mut out);
        out.extend(
            [
                "",
                "---",
                "Run `design-map brief <id> --agent` for the full anti-shallow agent brief and `design-map check --check-doc` to verify sync.",
                "",
            ]
            .map(String::from),
        );
        out.join("\n")
    }

    fn engine(&self, engine: &super::Engine, milestones: &[Row], out: &mut Vec<String>) {
        let alias = match engine.alias.as_str() {
            "" => String::new(),
            alias => format!(" ({alias})"),
        };
        out.extend([
            String::new(),
            format!("### {}{alias} — `{}`", engine.name, engine.group.word()),
            String::new(),
            engine.role.clone(),
        ]);
        if !engine.live_paths.is_empty() {
            out.extend([
                String::new(),
                format!("- **Live paths:** {}", codes(&engine.live_paths)),
            ]);
        }
        let mut items = self
            .map
            .items
            .iter()
            .filter(|i| i.engine == engine.id)
            .peekable();
        if items.peek().is_none() {
            out.extend(["", "_No mapped items yet._"].map(String::from));
            return;
        }
        let (head, rule) = if milestones.is_empty() {
            ("", "")
        } else {
            (" Milestone |", " --- |")
        };
        out.extend([
            String::new(),
            format!("| ID | Tier | Dialogue | Code Status |{head} Title | Focus |"),
            format!("| --- | --- | --- | --- | --- | --- |{rule}"),
        ]);
        for item in items {
            let focus = match &item.current_gap {
                Some(gap) if item.status == Status::Shallow => gap,
                _ => &item.scene,
            };
            let release = if milestones.is_empty() {
                String::new()
            } else {
                let row = milestones.iter().find(|m| m.id == item.milestone);
                let name = row.filter(|m| m.id.is_some()).map_or("—", |m| &m.name);
                format!(" {} |", cell(name))
            };
            out.push(format!(
                "| `{}` | {} | {} | `{}` |{release} {} | {} |",
                cell(&item.id),
                item.tier.word(),
                self.dialogue(item).label(),
                item.status.word(),
                cell(&item.title),
                cell(focus)
            ));
        }
    }

    /// Open gates first, then the ten newest decisions.
    fn feed(&self, out: &mut Vec<String>) {
        if self.decisions.is_empty() {
            return;
        }
        let mut sorted: Vec<_> = self.decisions.iter().collect();
        sorted.sort_by(|a, b| b.date.cmp(&a.date));
        let (gates, others): (Vec<_>, Vec<_>) = sorted
            .into_iter()
            .partition(|d| d.kind == DecisionKind::Gate);
        out.extend(["", "## Decisions & Open Gates", ""].map(String::from));
        for d in gates.into_iter().chain(others.into_iter().take(10)) {
            let was = d.was.as_ref();
            let was = was
                .map(|was| format!(" _(was: {was})_"))
                .unwrap_or_default();
            out.push(format!(
                "- **[{}] {} — {}:** {}{was}",
                d.kind.label(),
                d.date,
                d.title,
                d.now
            ));
        }
    }
}
