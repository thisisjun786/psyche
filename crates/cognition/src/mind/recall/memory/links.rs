// SPDX-License-Identifier: AGPL-3.0-only
use super::{Body, Claim, HashSet, Hit, Index, Item, Ref, Scope, search::best, sequence};
use crate::mind::korean::stem;

fn names(claim: &Claim) -> impl Iterator<Item = &str> {
    claim.about.iter().map(String::as_str).chain(
        claim
            .relation
            .iter()
            .flat_map(|r| [r.subject.as_str(), r.object.as_str()]),
    )
}

/// The same for every way to write a name, whatever Korean particle follows it.
pub(super) fn key(name: &str) -> String {
    stem(&name.trim().to_lowercase()).to_owned()
}

impl Index {
    pub(super) fn links(
        &self,
        seeds: &[Item],
        hints: &[String],
        scope: Scope,
        limit: usize,
    ) -> Vec<Hit> {
        let mut direct: HashSet<_> = hints
            .iter()
            .map(|s| key(s))
            .filter(|s| !s.is_empty())
            .collect();
        let mut evidence = HashSet::<&Ref>::new();
        let mut roots = HashSet::new();
        let mut parents = HashSet::new();
        for item in seeds {
            let Some(doc) = self.doc(item) else { continue };
            if self.visible(doc, scope).is_none() || !roots.insert(item) {
                continue;
            }
            match &doc.body {
                Body::Claim(c) => {
                    direct.extend(names(c).map(key).filter(|s| !s.is_empty()));
                    evidence.extend(
                        c.evidence
                            .iter()
                            .map(|q| &q.line)
                            .filter(|r| !self.fallen.contains(*r)),
                    );
                    parents.extend(c.derived_from.iter().filter_map(sequence));
                }
                Body::Line(line) => {
                    evidence.insert(&line.source);
                    let speaker = key(&line.speaker);
                    if !speaker.is_empty() {
                        direct.insert(speaker);
                    }
                }
            }
        }
        if limit == 0 || (roots.is_empty() && direct.is_empty()) {
            return Vec::new();
        }

        // Superseded names remain searchable as history, but cannot
        // silently rename another entity in the current graph.
        let names_scope = Scope {
            replaced: false,
            edition: None,
            stated: false,
            ..scope
        };
        let aliases = self
            .scoped(names_scope)
            .filter_map(|(doc, _)| {
                let (Item::Claim(id), Body::Claim(c)) = (&doc.item, &doc.body) else {
                    return None;
                };
                let r = c.relation.as_ref()?;
                if !matches!(
                    r.predicate.as_str(),
                    "same_as" | "not_same_as" | "document_link"
                ) || c.fiction
                    || self
                        .standing(*id, scope.known_by)
                        .any(|e| e.standing == super::Standing::Undecided)
                {
                    return None;
                }
                Some((key(&r.subject), r.predicate.as_str(), key(&r.object)))
            })
            .collect::<Vec<_>>();
        crate::mind::concept::expand_names(&mut direct, &aliases);

        // Keep the frontier separate so scan order cannot add another hop.
        let mut adjacent = HashSet::new();
        for (doc, _) in self.scoped(scope) {
            let Body::Claim(c) = &doc.body else { continue };
            let Some(r) = &c.relation else { continue };
            if matches!(
                r.predicate.as_str(),
                "same_as" | "not_same_as" | "document_link"
            ) {
                continue;
            }
            let a = key(&r.subject);
            let b = key(&r.object);
            if direct.contains(&a) && !b.is_empty() {
                adjacent.insert(b);
            } else if direct.contains(&b) && !a.is_empty() {
                adjacent.insert(a);
            }
        }
        best(
            self.scoped(scope).filter_map(|(doc, _)| {
                if roots.contains(&doc.item) {
                    return None;
                }
                let score = match &doc.body {
                    Body::Claim(c) => {
                        let shared = c.evidence.iter().any(|q| evidence.contains(&q.line))
                            || c.derived_from.iter().filter_map(sequence).any(|id| {
                                roots.contains(&Item::Claim(id)) || parents.contains(&id)
                            })
                            || matches!(&doc.item, Item::Claim(id) if parents.contains(id));
                        if shared {
                            3.0
                        } else {
                            names(c)
                                .map(|name| {
                                    let name = key(name);
                                    if direct.contains(&name) {
                                        2.0
                                    } else if adjacent.contains(&name) {
                                        1.0
                                    } else {
                                        0.0
                                    }
                                })
                                .fold(0.0, f64::max)
                        }
                    }
                    Body::Line(line) => {
                        if evidence.contains(&line.source) {
                            2.0
                        } else if direct.contains(&key(&line.speaker))
                            || line
                                .text
                                .split(|c: char| !c.is_alphanumeric())
                                .any(|word| direct.contains(&key(word)))
                        {
                            1.0
                        } else {
                            0.0
                        }
                    }
                };
                (score > 0.0).then_some((&doc.item, score))
            }),
            limit,
        )
    }
}
