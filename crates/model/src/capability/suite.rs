// SPDX-License-Identifier: AGPL-3.0-only
//! One short trial per option. Its answer is fixed, so the output shows
//! whether the option worked.
use psyche_outlets::{
    Use,
    capability::{Capability, Lane, Trial},
    image::{Frame, ImageRequest, Mask, Picture},
    judgment::Primitive,
    model::{Affinity, Block, Instructions, Message, Request, Role, Tool},
    thinking::Thinking,
};
use psyche_types::{Json, Lane as Queue, Shape};

/// A blue left half and a yellow right half, 64 by 64 pixels.
const PICTURE: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAMAAACdt4HsAAAABlBMVEUAAP///wBW3nahAAAAKklEQVR42u3MQREAAAwCINe/9CL49yAASXFFBAKBQCAQCAQCgUAgEKwHD5QACAGx6jEAAAAAAElFTkSuQmCC";
/// Hard enough that a thinking model thinks, with an answer of a few tokens.
const PUZZLE: &str = "What is the remainder when 7^222 is divided by 1000? \
    Reply with the number only and no explanation.";
/// Room for the thinking of any trial without a budget of its own.
const ROOM: u32 = 8192;

/// The options worth trying for most models of a lane. Add the exact sizes,
/// budgets and counts that the product uses.
#[must_use]
pub fn standard(lane: Lane) -> Vec<Capability> {
    use Capability::*;
    match lane {
        Lane::Text => vec![
            Answer,
            ThinkingOff,
            Effort("low".into()),
            Effort("medium".into()),
            Effort("high".into()),
            Tools,
            Schema,
            Vision,
        ],
        Lane::Embed => vec![EmbedStored, EmbedAsked],
        Lane::Rerank => vec![Rank],
        Lane::Decision => vec![Noul, Choice, Score, Box],
        Lane::Image => vec![Generate, Edit, Mask, References],
    }
}

/// `None` for an option that no trial can prove yet. It stays unverified and
/// costs no request.
pub(crate) fn trial(option: &Capability, model: &str) -> Option<Trial> {
    use Capability::*;
    let lines = |lines: &[&str]| lines.iter().map(ToString::to_string).collect::<Vec<_>>();
    Some(match option {
        Answer | ThinkingOff | Effort(_) | ThinkingBudget(_) | Tools | Schema | Vision => {
            Trial::Text(std::boxed::Box::new(text(option, model)))
        }
        EmbedStored | EmbedAsked | Dimensions(_) => Trial::Embed {
            texts: lines(&[
                "The cat sleeps on the sofa.",
                "A cat is asleep on the couch.",
                "Interest rates rose by half a percent.",
            ]),
            purpose: if *option == EmbedAsked {
                Use::Asked
            } else {
                Use::Stored
            },
            dimensions: match option {
                Dimensions(count) => Some(*count),
                _ => None,
            },
        },
        Rank | Top(_) => {
            let mut documents = lines(&[
                "Bread needs flour, water, salt and yeast.",
                "The capital of France is Paris.",
                "Whales are mammals that live in the sea.",
            ]);
            let top = match option {
                Top(count @ 1..=100) => {
                    // One more than the limit, or the limit would show nothing.
                    for n in documents.len()..=*count {
                        documents.push(format!("Box {n} holds screws."));
                    }
                    Some(*count)
                }
                Top(_) => return None,
                _ => None,
            };
            Trial::Rerank {
                question: "What is the capital of France?".into(),
                documents,
                top,
            }
        }
        Noul | Choice | Score | Box => {
            let (prompt, primitive) = match option {
                Noul => ("Is seven greater than three?", Primitive::Noul),
                Choice => (
                    "Which of these is an animal?",
                    Primitive::Choice {
                        options: lines(&["table", "horse", "river"]),
                    },
                ),
                Score => (
                    "Grade how well the answer \"4\" fits the question \"What is 2 + 2?\". \
                     The highest grade means correct.",
                    Primitive::Score {
                        grades: vec![0, 1, 2],
                    },
                ),
                _ => (
                    "Mark the blue area.",
                    Primitive::Box {
                        images: vec![format!("data:image/png;base64,{PICTURE}")],
                    },
                ),
            };
            Trial::Decision {
                prompt: prompt.into(),
                primitive,
            }
        }
        Generate
        | Edit
        | Mask
        | References
        | Size { .. }
        | Aspect { .. }
        | Quality(_)
        | Count(_) => Trial::Image(std::boxed::Box::new(image(option)?)),
        Unknown(_) => return None,
    })
}

/// The edits end with colors that only the option can produce. The masked trial
/// never says where to paint, so that a dropped or inverted mask shows.
fn image(option: &Capability) -> Option<ImageRequest> {
    const SIDE: u32 = 1024;
    const BLUE: [u8; 3] = [0, 0, 255];
    let plain = |color| Picture::paint(SIDE, SIDE, move |_, _| color);
    let mut request = ImageRequest::new(match option {
        Capability::Edit => {
            "Change the yellow right half to solid red. Keep the blue left half exactly as it is."
        }
        Capability::Mask => "Paint the masked area solid red. Change nothing else.",
        Capability::References => {
            "Make one picture of two plain halves. Fill the left half with the color of the first \
             image and the right half with the color of the second image."
        }
        _ => "A plain red circle on a white background.",
    });
    match option {
        Capability::Edit => {
            let half = |x, _| if x < SIDE / 2 { BLUE } else { [255, 255, 0] };
            request.base = Some(Picture::paint(SIDE, SIDE, half)?);
        }
        Capability::Mask => {
            request.base = Some(plain(BLUE)?);
            request.mask = Some(Mask::new(SIDE, SIDE, |x, _| x >= SIDE / 2)?);
        }
        Capability::References => {
            request.references = vec![plain([255, 0, 0])?, plain([0, 200, 0])?];
        }
        Capability::Size { width, height } => {
            request.frame = Frame::Size {
                width: *width,
                height: *height,
            };
        }
        Capability::Aspect { width, height } => {
            request.frame = Frame::Aspect {
                width: *width,
                height: *height,
            };
        }
        Capability::Quality(name) => request.quality = Some(name.clone()),
        Capability::Count(count) => request.count = *count,
        _ => {}
    }
    request.check().ok()?;
    Some(request)
}

fn text(option: &Capability, model: &str) -> Request {
    let (effort, thinking) = match option {
        Capability::ThinkingOff => Thinking::Off,
        Capability::Effort(level) => Thinking::Effort(level.clone()),
        Capability::ThinkingBudget(tokens) => Thinking::BudgetTokens(*tokens),
        _ => Thinking::Default,
    }
    .settings();
    let max_output = match option {
        Capability::ThinkingBudget(tokens) => tokens.saturating_add(ROOM),
        _ => ROOM,
    };
    let question = match option {
        Capability::Answer => "What is 17 * 23? Reply with the number only.",
        Capability::Tools => "Record the code K7Q2 with the tool.",
        // Nothing here asks for JSON, so only the schema can produce it.
        Capability::Schema => "Paris has 37 bridges over the Seine.",
        Capability::Vision => {
            "Name the color of the left half and then of the right half. Reply with two words."
        }
        _ => PUZZLE,
    };
    let mut blocks = vec![Block::Text(question.into())];
    if *option == Capability::Vision {
        blocks.insert(
            0,
            Block::Image {
                mime: "image/png".into(),
                base64: PICTURE.into(),
            },
        );
    }
    let tools = (*option == Capability::Tools).then(|| Tool {
        name: "record_code".into(),
        about: "Record a code.".into(),
        schema: Json(
            r#"{"type":"object","properties":{"code":{"type":"string"}},"required":["code"],"additionalProperties":false}"#
                .into(),
        ),
    });
    let shape = (*option == Capability::Schema).then(|| Shape {
        name: "bridges".into(),
        schema: Json(
            r#"{"type":"object","properties":{"place":{"type":"string"},"bridges":{"type":"integer"}},"required":["place","bridges"],"additionalProperties":false}"#
                .into(),
        ),
        tries: 1,
    });
    let lane = Queue("probe".into());
    Request {
        model: model.into(),
        thinking,
        effort,
        max_output,
        affinity: Affinity::Lane(lane.clone()),
        lane,
        tools: tools.into_iter().collect(),
        instructions: Instructions::default(),
        messages: vec![Message {
            role: Role::User,
            blocks,
        }],
        shape,
    }
}
