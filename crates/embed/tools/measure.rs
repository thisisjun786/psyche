// SPDX-License-Identifier: AGPL-3.0-only
use futures_lite::future::block_on;
use psys_embed::{LocalEmbed, LocalJudge};
use psys_outlets::{Cancel, Embed, Ranked, Rerank, Use};
use std::{path::PathBuf, time::Instant};

const QUESTION: &str = "Where did the team leave the spare keys?";
const TEXTS: [&str; 8] = [
    "The team left the spare keys in the top drawer of the reception desk.",
    "Dark chocolate and orange zest make a good combination in the cake.",
    "A short stretch of the coastal trail will close for repairs next month.",
    "A second release will include a new calendar and faster search.",
    "The evening train now departs from the east side of the station.",
    "The garden needs water twice a week in summer.",
    "Two new volunteers will help the team prepare for the next event.",
    "The meeting room on the third floor has space for twelve people.",
];

enum Case {
    Vector(LocalEmbed),
    Score(LocalJudge),
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cache = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .ok_or("expected cache directory")?,
    );
    let mut cases = Vec::new();
    let texts = TEXTS.map(String::from);
    let questions = [QUESTION.to_owned()];
    let cancel = Cancel::default();
    for name in [
        "exp-models/dragonkue-KoEn-E5-Tiny",
        "BAAI/bge-small-en-v1.5",
        "sentence-transformers/all-MiniLM-L6-v2",
        "sentence-transformers/all-MiniLM-L12-v2",
    ] {
        let model = LocalEmbed::open(&cache, name)?;
        assert_eq!(model.name(), name);
        cases.push((name, Case::Vector(model)));
    }
    for name in [
        "hindsight-ai/hs-rerank-1",
        "cross-encoder/ms-marco-MiniLM-L6-v2",
    ] {
        cases.push((name, Case::Score(LocalJudge::open(&cache, name)?)));
    }
    let mut times = vec![Vec::new(); cases.len()];
    for round in 0..12 {
        for offset in 0..cases.len() {
            let i = (round + offset) % cases.len();
            let (name, case) = &cases[i];
            let start = Instant::now();
            let (first, second) = match case {
                Case::Vector(model) => {
                    let q =
                        block_on(model.embed(&questions, Use::Asked, &cancel)).map_err(|e| e.0)?;
                    let first = start.elapsed();
                    let rows =
                        block_on(model.embed(&texts, Use::Stored, &cancel)).map_err(|e| e.0)?;
                    let second = start.elapsed() - first;
                    assert_eq!(q.len(), 1);
                    assert_eq!(rows.len(), texts.len());
                    for row in rows.iter().chain(&q) {
                        assert_eq!(row.len(), model.dims());
                        assert!((row.iter().map(|x| x * x).sum::<f32>() - 1.).abs() < 1e-4);
                    }
                    let dot = |v: &[f32]| v.iter().zip(&q[0]).map(|(x, y)| x * y).sum::<f32>();
                    assert!(dot(&rows[0]) > dot(&rows[1]), "{name}");
                    (first, second)
                }
                Case::Score(model) => {
                    let one = block_on(model.rerank(QUESTION, &texts[..1], None, &cancel))
                        .map_err(|e| e.0)?;
                    let first = start.elapsed();
                    let rows =
                        block_on(model.rerank(QUESTION, &texts, None, &cancel)).map_err(|e| e.0)?;
                    let second = start.elapsed() - first;
                    let score = |ranking: &[Ranked], index| {
                        let place = ranking.iter().find(|place| place.index == index);
                        place.expect("every document has a place").score
                    };
                    let (first_text, second_text) = (score(&rows, 0), score(&rows, 1));
                    assert_eq!(rows.len(), texts.len());
                    assert_eq!(one.len(), 1);
                    assert!(
                        (one[0].score - first_text).abs() < 1e-4 && first_text > second_text,
                        "{name}"
                    );
                    (first, second)
                }
            };
            if round > 0 {
                times[i].push([first.as_secs_f64() * 1000., second.as_secs_f64() * 1000.]);
            }
        }
    }
    for ((name, _), mut samples) in cases.iter().zip(times) {
        print!("{name}");
        for i in 0..2 {
            samples.sort_by(|a, b| a[i].total_cmp(&b[i]));
            print!(
                " {:.3} [{:.3}, {:.3}] ms",
                samples[5][i], samples[0][i], samples[10][i]
            );
        }
        println!();
    }
    Ok(())
}
