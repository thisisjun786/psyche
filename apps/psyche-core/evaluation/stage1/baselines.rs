// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Local strategy baselines. Neither calls a model or reads the answer key.
use super::{Arm, Memory};
use std::collections::{BTreeMap, BTreeSet as Set};

fn terms(text: &str) -> Set<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 2)
        .map(str::to_lowercase)
        .filter(|w| {
            !matches!(
                w.as_str(),
                "the"
                    | "what"
                    | "who"
                    | "which"
                    | "did"
                    | "from"
                    | "and"
                    | "for"
                    | "was"
                    | "how"
                    | "when"
                    | "after"
                    | "both"
                    | "with"
            )
        })
        .collect()
}

fn overlap(a: &Set<String>, b: &Set<String>) -> usize {
    a.intersection(b).count()
}

pub fn rank(arm: Arm, rows: &[Memory], question: &str) -> Vec<Memory> {
    let q = terms(question);
    let docs: Vec<_> = rows.iter().map(|m| terms(m.text)).collect();
    let lexical: Vec<_> = docs.iter().map(|d| overlap(&q, d)).collect();
    let mut order: Vec<_> = (0..rows.len()).collect();
    if arm == Arm::Speaker {
        // Represent the speaker by session vocabularies and recurring interests.
        let mut sessions = BTreeMap::<u8, Set<String>>::new();
        for (m, d) in rows.iter().zip(&docs) {
            sessions.entry(m.day).or_default().extend(d.iter().cloned());
        }
        let repeated = |d: &Set<String>| {
            d.intersection(&q)
                .map(|t| sessions.values().filter(|s| s.contains(t)).count())
                .sum::<usize>()
        };
        order.retain(|&i| overlap(&sessions[&rows[i].day], &q) > 0);
        order.sort_by_key(|&i| {
            std::cmp::Reverse((
                overlap(&sessions[&rows[i].day], &q),
                repeated(&docs[i]),
                lexical[i],
                rows[i].day,
            ))
        });
    } else {
        // Distributional similarity: cosine in the corpus term/document space.
        // Project each bag of words onto all documents before comparing it.
        let norm = |v: &[usize]| (v.iter().map(|x| x * x).sum::<usize>() as f64).sqrt();
        let semantic = docs
            .iter()
            .map(|d| {
                let v: Vec<_> = docs.iter().map(|other| overlap(d, other)).collect();
                let dot = v.iter().zip(&lexical).map(|(a, b)| a * b).sum::<usize>();
                (dot as f64 / (norm(&v) * norm(&lexical)).max(1.0) * 1e6) as usize
            })
            .collect();
        // Walk one shared proper name from each lexical hit.
        let entities: Vec<Set<_>> = rows
            .iter()
            .map(|m| {
                m.text
                    .split_whitespace()
                    .skip(1)
                    .filter(|w| w.starts_with(char::is_uppercase))
                    .flat_map(terms)
                    .collect()
            })
            .collect();
        let graph = entities
            .iter()
            .enumerate()
            .map(|(i, names)| {
                entities
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| *j != i && lexical[*j] > 0)
                    .map(|(_, seed)| overlap(names, seed))
                    .sum()
            })
            .collect();
        let temporal = rows
            .iter()
            .enumerate()
            .map(|(i, m)| {
                if lexical[i] == 0 {
                    return 0;
                }
                let event = m
                    .text
                    .split_once("June ")
                    .and_then(|(_, s)| s.trim_end_matches('.').parse::<u8>().ok());
                let day = if q.contains("mention") || q.contains("said") {
                    m.day
                } else {
                    event.unwrap_or(m.day)
                };
                if q.contains("first") || q.contains("before") {
                    32 - usize::from(day)
                } else {
                    usize::from(day)
                }
            })
            .collect();
        let mut score = vec![0.; rows.len()];
        for channel in [lexical, semantic, graph, temporal] {
            let mut hits: Vec<_> = order.iter().copied().filter(|&i| channel[i] > 0).collect();
            hits.sort_by_key(|&i| std::cmp::Reverse((channel[i], rows[i].day)));
            for (rank, i) in hits.into_iter().enumerate() {
                score[i] += 1. / (61 + rank) as f64;
            }
        }
        order.retain(|&i| score[i] > 0.);
        order.sort_by(|&i, &j| score[j].total_cmp(&score[i]));
    }
    order.into_iter().map(|i| rows[i]).collect()
}
