// SPDX-License-Identifier: MIT
//! Decide from real output whether an option worked.
use super::{Answered, Capability, Failure, Output, Trial, Verdict};
use crate::{
    image::{self, Pixels},
    judgment::{Judgment, Primitive},
};
use serde_json::Value;

/// Output tokens that no visible text explains and that are still no thinking,
/// such as the marks around an answer.
const SLACK: u64 = 16;

type Proof = Result<(), Failure>;

fn need(shown: bool) -> Proof {
    shown.then_some(()).ok_or(Failure::WrongOutput)
}

/// What the output proves about an option. The trial has to be the one that
/// the output answers.
#[must_use]
pub fn judge(option: &Capability, trial: &Trial, output: &Output) -> Verdict {
    let proof = match (trial, output) {
        (Trial::Text(_), Output::Text(answer)) => text(option, answer),
        (Trial::Embed { texts, .. }, Output::Vectors(vectors)) => embed(option, texts, vectors),
        (Trial::Rerank { documents, .. }, Output::Ranking(scores)) => {
            rerank(option, documents.len(), scores)
        }
        (Trial::Decision { primitive, .. }, Output::Decision(judgment)) => {
            decision(primitive, judgment)
        }
        (Trial::Image(_), Output::Images { files, quality }) => {
            images(option, files, quality.as_deref())
        }
        _ => Err(Failure::WrongOutput),
    };
    proof.map_or_else(Verdict::Failed, |()| Verdict::Verified)
}

/// Tokens that the visible answer cannot account for. A token stands for at
/// least one byte, so this never counts visible text as hidden thinking. The
/// model may have thought more than this, so it can prove an option broken but
/// never prove a limit kept.
fn hidden(answer: &Answered) -> Option<u64> {
    let visible = answer.text.len() as u64 + SLACK;
    Some(answer.output_tokens?.saturating_sub(visible))
}

fn text(option: &Capability, answer: &Answered) -> Proof {
    let said = answer.text.trim();
    let counted = answer.thinking_tokens;
    match option {
        Capability::Answer => need(said.contains("391")),
        Capability::ThinkingOff => {
            need(!said.is_empty())?;
            if answer.thinking || counted.is_some_and(|n| n > 0) {
                return Err(Failure::StillThinking);
            }
            match (hidden(answer), counted) {
                (Some(1..), _) => Err(Failure::StillThinking),
                (Some(0), Some(0)) => Ok(()),
                // Only the provider's own count rules out a short thought.
                _ => Err(Failure::Unmeasured),
            }
        }
        Capability::Effort(_) | Capability::ThinkingBudget(_) => {
            need(!said.is_empty())?;
            let hidden = hidden(answer);
            if !answer.thinking && counted.unwrap_or(0) == 0 && hidden.unwrap_or(0) == 0 {
                return Err(if counted.is_none() && hidden.is_none() {
                    Failure::Unmeasured
                } else {
                    Failure::NoThinking
                });
            }
            if let Capability::ThinkingBudget(budget) = option {
                let budget = u64::from(*budget);
                if counted.max(hidden).is_some_and(|spent| spent > budget) {
                    return Err(Failure::OverBudget);
                }
                // Without a count, all output is the most it can have thought.
                if counted
                    .or(answer.output_tokens)
                    .is_none_or(|most| most > budget)
                {
                    return Err(Failure::Unmeasured);
                }
            }
            Ok(())
        }
        Capability::Tools => {
            let [(tool, args)] = answer.calls.as_slice() else {
                return Err(Failure::WrongOutput);
            };
            let args: Value = serde_json::from_str(&args.0).unwrap_or_default();
            need(tool == "record_code" && args["code"] == "K7Q2")
        }
        Capability::Schema => {
            let value: Value = serde_json::from_str(said).unwrap_or_default();
            need(
                value.as_object().is_some_and(|fields| fields.len() == 2)
                    && value["place"] == "Paris"
                    && value["bridges"].as_u64() == Some(37),
            )
        }
        Capability::Vision => {
            let said = said.to_lowercase();
            need(matches!(
                (said.find("blue"), said.find("yellow")),
                (Some(left), Some(right)) if left < right
            ))
        }
        _ => Err(Failure::WrongOutput),
    }
}

fn embed(option: &Capability, texts: &[String], vectors: &[Vec<f32>]) -> Proof {
    let length = vectors.first().map_or(0, Vec::len);
    let sound = |vector: &Vec<f32>| {
        vector.len() == length
            && vector.iter().all(|x| x.is_finite())
            && vector.iter().any(|x| *x != 0.0)
    };
    need(vectors.len() == texts.len() && length > 0 && vectors.iter().all(sound))?;
    if let Capability::Dimensions(wanted) = option {
        need(length == *wanted)?;
    }
    let [first, same, other] = vectors else {
        return Err(Failure::WrongOutput);
    };
    // The first two texts say the same thing. The third one does not.
    need(cosine(first, same) > cosine(first, other))
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
    let dot = |a: &[f32], b: &[f32]| -> f64 {
        let pairs = a.iter().zip(b);
        pairs.map(|(x, y)| f64::from(*x) * f64::from(*y)).sum()
    };
    dot(a, b) / (dot(a, a) * dot(b, b)).sqrt()
}

/// The second document of the trial is the one that answers the question.
fn rerank(option: &Capability, documents: usize, scores: &[(usize, f32)]) -> Proof {
    let wanted = match option {
        Capability::Top(count) => *count,
        _ => documents,
    };
    let mut places: Vec<_> = scores.iter().map(|(at, _)| *at).collect();
    places.sort_unstable();
    places.dedup();
    need(
        scores.len() == wanted
            && places.len() == wanted
            && places.iter().all(|at| *at < documents)
            && scores.iter().all(|(_, score)| score.is_finite()),
    )?;
    let best = scores.iter().find(|(at, _)| *at == 1);
    let best = best.ok_or(Failure::WrongOutput)?.1;
    need(scores.iter().all(|(at, score)| *at == 1 || *score < best))
}

/// The expected answers are yes, the second option, the highest grade and the
/// left half of the picture.
fn decision(primitive: &Primitive, judgment: &Judgment) -> Proof {
    need(judgment.confidence(primitive).is_some())?;
    let highest = |shares: &[f32], at: usize| {
        shares
            .iter()
            .enumerate()
            .all(|(i, share)| i == at || *share < shares[at])
    };
    need(match judgment {
        Judgment::Refused => false,
        Judgment::Noul { yes } => *yes > 0.5,
        Judgment::Choice { probabilities } => highest(probabilities, 1),
        Judgment::Score { probabilities } => highest(probabilities, probabilities.len() - 1),
        Judgment::Box {
            bounds: [left, top, right, bottom],
            ..
        } => {
            let area = (right - left) * (bottom - top);
            let shared = (right.min(0.5) - left).max(0.0) * (bottom - top);
            shared / (area + 0.5 - shared) > 0.5
        }
    })
}

fn images(option: &Capability, files: &[Vec<u8>], quality: Option<&str>) -> Proof {
    let sizes: Option<Vec<_>> = files.iter().map(|file| image::size(file)).collect();
    let sizes = sizes
        .filter(|sizes| !sizes.is_empty())
        .ok_or(Failure::WrongOutput)?;
    match option {
        Capability::Generate => Ok(()),
        Capability::Count(count) => need(sizes.len() == *count),
        Capability::Size { width, height } => {
            need(sizes.iter().all(|size| *size == (*width, *height)))
        }
        Capability::Aspect { width, height } => {
            let wanted = f64::from(*width) / f64::from(*height);
            let near =
                |(w, h): &(u32, u32)| (f64::from(*w) / f64::from(*h) / wanted - 1.0).abs() < 0.02;
            need(sizes.iter().all(near))
        }
        // Pixels do not show a quality setting. Only the provider's report of
        // what it applied can, and without one nothing is proven.
        Capability::Quality(wanted) => match quality {
            Some(applied) => need(applied == wanted),
            None => Err(Failure::Unmeasured),
        },
        // The trials say which color each half has to have in the end. Without a
        // mask in the right polarity, the wrong half turns red.
        Capability::Edit | Capability::Mask => halves(files, blue, red),
        Capability::References => halves(files, red, green),
        _ => Err(Failure::Unmeasured),
    }
}

type Color = fn([u8; 4]) -> bool;

/// One channel stands well above both others.
fn leads(high: u8, others: [u8; 2]) -> bool {
    let most = u16::from(others[0].max(others[1]));
    high >= 96 && u16::from(high) >= most + 48
}
fn red([r, g, b, _]: [u8; 4]) -> bool {
    leads(r, [g, b])
}
fn green([r, g, b, _]: [u8; 4]) -> bool {
    leads(g, [r, b])
}
fn blue([r, g, b, _]: [u8; 4]) -> bool {
    leads(b, [r, g])
}

fn halves(files: &[Vec<u8>], left: Color, right: Color) -> Proof {
    for file in files {
        // Only PNG pixels are read here.
        let pixels = Pixels::read(file).ok_or(Failure::Unmeasured)?;
        need(pixels.share(0.0, 0.5, left) > 0.8 && pixels.share(0.5, 1.0, right) > 0.8)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(text: &str, tokens: Option<u64>, output: Option<u64>) -> Answered {
        Answered {
            text: text.into(),
            thinking_tokens: tokens,
            output_tokens: output,
            ..Answered::default()
        }
    }

    #[test]
    fn thinking_off_needs_no_blocks_no_count_and_no_unexplained_output() {
        use Failure::*;
        let off = |answer: &Answered| text(&Capability::ThinkingOff, answer);
        assert_eq!(off(&answer("49", Some(0), Some(3))), Ok(()));
        // Reported thinking, and thinking that shows only in the bill.
        assert_eq!(off(&answer("49", Some(1), Some(3))), Err(StillThinking));
        assert_eq!(off(&answer("49", None, Some(400))), Err(StillThinking));
        assert_eq!(off(&answer("49", Some(0), Some(400))), Err(StillThinking));
        let mut block = answer("49", Some(0), Some(3));
        block.thinking = true;
        assert_eq!(off(&block), Err(StillThinking));
        // Without a count nothing rules hidden thinking out, however short.
        assert_eq!(off(&answer("49", None, Some(3))), Err(Unmeasured));
        assert_eq!(off(&answer("49", None, None)), Err(Unmeasured));
        assert_eq!(off(&answer("", Some(0), Some(0))), Err(WrongOutput));
    }

    #[test]
    fn an_effort_or_budget_needs_visible_or_counted_thinking() {
        use Failure::*;
        let effort = |answer: &Answered| text(&Capability::Effort("high".into()), answer);
        assert_eq!(effort(&answer("49", Some(200), Some(203))), Ok(()));
        assert_eq!(effort(&answer("49", None, Some(203))), Ok(()));
        assert_eq!(effort(&answer("49", Some(0), Some(3))), Err(NoThinking));
        assert_eq!(effort(&answer("49", None, None)), Err(Unmeasured));
        let budget = |answer: &Answered| text(&Capability::ThinkingBudget(1024), answer);
        assert_eq!(budget(&answer("49", Some(900), None)), Ok(()));
        assert_eq!(budget(&answer("49", None, Some(1024))), Ok(()));
        // It may have thought 1,039 tokens, or fewer than the budget.
        assert_eq!(budget(&answer("49", None, Some(1040))), Err(Unmeasured));
        assert_eq!(budget(&answer("49", None, Some(9000))), Err(OverBudget));
        assert_eq!(budget(&answer("49", Some(9), Some(9000))), Err(OverBudget));
        assert_eq!(budget(&answer("49", Some(0), Some(3))), Err(NoThinking));
    }

    #[test]
    fn numbers_and_pictures_have_to_show_the_option() {
        let texts = vec![String::new(); 3];
        let near = vec![vec![1.0, 0.0], vec![0.9, 0.1], vec![0.0, 1.0]];
        assert_eq!(embed(&Capability::Dimensions(2), &texts, &near), Ok(()));
        assert!(embed(&Capability::Dimensions(3), &texts, &near).is_err());
        let flat = vec![vec![1.0, 0.0]; 3];
        assert!(embed(&Capability::EmbedStored, &texts, &flat).is_err());

        let ranked = [(1, 0.9), (0, 0.2), (2, 0.1)];
        assert_eq!(rerank(&Capability::Rank, 3, &ranked), Ok(()));
        // The provider ignored the limit.
        assert!(rerank(&Capability::Top(1), 3, &ranked).is_err());
        assert!(rerank(&Capability::Rank, 3, &[(0, 0.5), (1, 0.5), (2, 0.5)]).is_err());

        let half = |right| Judgment::Box {
            image_index: 0,
            bounds: [0.0, 0.0, right, 1.0],
            confidence: 0.9,
        };
        let images = Primitive::Box {
            images: vec!["one".into()],
        };
        assert_eq!(decision(&images, &half(0.5)), Ok(()));
        assert!(decision(&images, &half(1.0)).is_err());
        assert!(decision(&Primitive::Noul, &Judgment::Noul { yes: 0.5 }).is_err());

        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend([0, 0, 4, 0, 0, 0, 2, 0]);
        let files = vec![png];
        let shows = |option| super::images(&option, &files, None);
        let size = |width, height| Capability::Size { width, height };
        assert_eq!(shows(size(1024, 512)), Ok(()));
        assert!(shows(size(512, 512)).is_err());
        assert_eq!(
            shows(Capability::Aspect {
                width: 2,
                height: 1
            }),
            Ok(())
        );
        assert!(shows(Capability::Count(2)).is_err());
        let quality = Capability::Quality("high".into());
        assert_eq!(shows(quality), Err(Failure::Unmeasured));
        assert!(super::images(&Capability::Generate, &[b"{}".to_vec()], None).is_err());
    }

    #[test]
    fn edits_are_judged_by_the_colors_of_each_half() {
        let picture = |left: [u8; 3], right: [u8; 3]| {
            let paint = move |x, _| if x < 32 { left } else { right };
            let picture = image::Picture::paint(64, 64, paint).unwrap();
            vec![picture.bytes().to_vec()]
        };
        let shows = |option, files: &[Vec<u8>]| super::images(&option, files, None);
        let (red, green, blue) = ([220, 40, 30], [30, 180, 60], [20, 30, 230]);
        let wrong = Err(Failure::WrongOutput);
        assert_eq!(shows(Capability::Mask, &picture(blue, red)), Ok(()));
        // An inverted mask, an ignored mask and an untouched picture.
        for (left, right) in [(red, blue), (red, red), (blue, blue)] {
            assert_eq!(shows(Capability::Mask, &picture(left, right)), wrong);
        }
        assert_eq!(shows(Capability::Edit, &picture(blue, red)), Ok(()));
        assert_eq!(
            shows(Capability::Edit, &picture(blue, [250, 240, 20])),
            wrong
        );
        assert_eq!(shows(Capability::References, &picture(red, green)), Ok(()));
        // The second reference was dropped.
        assert_eq!(shows(Capability::References, &picture(red, red)), wrong);
        let mut broken = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        broken.extend([0, 0, 4, 0, 0, 0, 2, 0]);
        assert_eq!(shows(Capability::Edit, &[broken]), Err(Failure::Unmeasured));
    }
}
