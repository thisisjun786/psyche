// SPDX-License-Identifier: AGPL-3.0-only
use super::{Attempt, Call, Encoded, Reply, sized, unsupported};
use base64::{Engine, prelude::BASE64_STANDARD};
use psyche_outlets::image::{Frame, ImageRequest, Polarity};
use reqwest::Url;
use serde_json::{Value, json};

const MAX_FILE: usize = 20 << 20;
const RATIOS: [(u32, u32); 15] = [
    (21, 9),
    (2, 1),
    (16, 9),
    (3, 2),
    (7, 5),
    (4, 3),
    (5, 4),
    (1, 1),
    (4, 5),
    (3, 4),
    (5, 7),
    (2, 3),
    (9, 16),
    (1, 2),
    (9, 21),
];

pub(super) fn encode(model: &str, prompt: &str, request: &ImageRequest) -> Encoded {
    // The families take different fields and ignore the ones they do not know.
    let (third, newest) = (model.starts_with("flux-3-image"), model == "flux-3.1-image");
    let second = model.starts_with("flux-2-");
    if !(second || third || newest) {
        return Err(unsupported("This FLUX model is not supported"));
    }
    if request.count != 1 {
        return Err(unsupported("This provider makes one picture at a time"));
    }
    if request.mask.is_some() && !newest {
        return Err(unsupported("This FLUX model does not take a mask"));
    }
    let inputs: Vec<_> = request.base.iter().chain(&request.references).collect();
    let most = match (second, request.mask.is_some()) {
        (true, _) => 8,
        (false, true) => 9,
        (false, false) => 10,
    };
    if inputs.len() > most {
        return Err(unsupported(
            "This FLUX model does not take this many pictures",
        ));
    }
    if inputs
        .iter()
        .any(|picture| picture.bytes().len() > MAX_FILE)
    {
        return Err(unsupported("A picture is too large for this provider"));
    }
    let mut body = json!({ "prompt": prompt });
    // The older full model picks the format itself.
    if model != "flux-3-image" {
        body["output_format"] = json!("png");
    }
    if model == "flux-3-image" {
        // Do not let the prompt start a web search.
        body["grounding"] = json!(false);
    }
    let files: Vec<_> = inputs
        .iter()
        .map(|picture| BASE64_STANDARD.encode(picture.bytes()))
        .collect();
    if second {
        for (at, file) in files.into_iter().enumerate() {
            let field = match at {
                0 => "input_image".to_owned(),
                _ => format!("input_image_{}", at + 1),
            };
            body[field] = json!(file);
        }
    } else if !files.is_empty() {
        body["images"] = json!(files);
    }
    if let Some(mask) = &request.mask {
        body["mask"] = json!(BASE64_STANDARD.encode(mask.png(Polarity::WhiteChanges)));
    }
    match &request.quality {
        Some(mode) if newest && matches!(mode.as_str(), "fast" | "quality") => {
            body["mode"] = json!(mode);
        }
        Some(_) => return Err(unsupported("This FLUX model does not have this quality")),
        None => {}
    }
    let size = match request.frame {
        Frame::Auto => None,
        Frame::Size { width, height } => Some((width, height)),
        Frame::Aspect { width, height } if second => Some(
            sized(width, height).ok_or(unsupported("This provider has no size with this ratio"))?,
        ),
        Frame::Aspect { width, height } => {
            let same = |(w, h): &&(u32, u32)| {
                u64::from(*w) * u64::from(height) == u64::from(*h) * u64::from(width)
            };
            let (w, h) = RATIOS
                .iter()
                .find(same)
                .ok_or(unsupported("This provider does not have this ratio"))?;
            body["aspect_ratio"] = json!(format!("{w}:{h}"));
            None
        }
    };
    if let Some((width, height)) = size {
        body["width"] = json!(width);
        body["height"] = json!(height);
    }
    Ok(Call {
        path: format!("v1/{model}"),
        body,
    })
}

/// The bill, first an estimate and later the final amount.
pub(super) fn count(attempt: &mut Attempt, body: &Value) {
    attempt.unit("credits", &body["cost"]);
    attempt.unit("input_megapixels", &body["input_mp"]);
    attempt.unit("output_megapixels", &body["output_mp"]);
}

/// The provider's own hosts. Its regions and deliveries have their own names.
pub(super) fn family(url: &Url) -> bool {
    let named = |host: &str| host == "bfl.ai" || host.ends_with(".bfl.ai");
    url.scheme() == "https" && url.port().is_none() && url.host_str().is_some_and(named)
}

pub(super) enum State {
    /// Also for an answer that settles nothing.
    Working,
    Ready(Value),
    Moderated(Value),
    Failed(Value),
    /// The account may not ask. The job goes on without us.
    Denied,
}

pub(super) fn state(reply: &Reply, job: &str) -> State {
    if matches!(reply.status, 401..=403) {
        return State::Denied;
    }
    if reply.status != 200 {
        return State::Working;
    }
    let body = reply.json();
    // An answer about another job says nothing about this one.
    if body["id"].as_str().is_some_and(|id| id != job) {
        return State::Working;
    }
    match body["status"].as_str() {
        Some("Ready") => State::Ready(body),
        Some("Request Moderated" | "Content Moderated") => State::Moderated(body),
        Some("Error" | "Failed" | "No Card Generated") => State::Failed(body),
        // A job can be unknown for a moment after it was accepted.
        _ => State::Working,
    }
}
