// SPDX-License-Identifier: AGPL-3.0-only
use super::{Attempt, Call, Encoded, Made, sized, unsupported};
use base64::{Engine, prelude::BASE64_STANDARD};
use psyche_outlets::image::{Frame, ImageError, ImageRequest, Picture, Polarity};
use serde_json::{Value, json};

const MAX_INPUTS: usize = 16;
const MAX_URL: usize = 20 << 20;
const MAX_MASK: usize = 4 << 20;

fn data(mime: &str, bytes: &[u8]) -> Result<Value, ImageError> {
    let url = format!("data:{mime};base64,{}", BASE64_STANDARD.encode(bytes));
    if url.len() > MAX_URL {
        return Err(unsupported("A picture is too large for this provider"));
    }
    Ok(json!({ "image_url": url }))
}

fn size(frame: Frame) -> Result<Option<String>, ImageError> {
    let (width, height) = match frame {
        Frame::Auto => return Ok(None),
        Frame::Size { width, height } => (width, height),
        Frame::Aspect { width, height } => {
            sized(width, height).ok_or(unsupported("This provider has no size with this ratio"))?
        }
    };
    let pixels = u64::from(width) * u64::from(height);
    let (long, short) = (u64::from(width.max(height)), u64::from(width.min(height)));
    if width % 16 != 0
        || height % 16 != 0
        || long > 3 * short
        || !(655_360..=8_294_400).contains(&pixels)
    {
        return Err(unsupported("This provider does not make this size"));
    }
    Ok(Some(format!("{width}x{height}")))
}

pub(super) fn encode(model: &str, prompt: &str, request: &ImageRequest) -> Encoded {
    if request.count > 10 {
        return Err(unsupported(
            "This provider makes at most ten pictures at once",
        ));
    }
    let mut body = json!({
        "model":model,"prompt":prompt,"n":request.count,"output_format":"png",
    });
    if let Some(size) = size(request.frame)? {
        body["size"] = json!(size);
    }
    if let Some(quality) = &request.quality {
        body["quality"] = json!(quality);
    }
    let inputs: Vec<_> = request.base.iter().chain(&request.references).collect();
    if inputs.is_empty() {
        return Ok(Call {
            path: "v1/images/generations".into(),
            body,
        });
    }
    if inputs.len() > MAX_INPUTS {
        return Err(unsupported("This provider takes at most sixteen pictures"));
    }
    let images: Result<Vec<_>, _> = inputs
        .iter()
        .map(|picture| data(picture.mime(), picture.bytes()))
        .collect();
    body["images"] = json!(images?);
    // The mask applies to the first picture, which is the base.
    if let Some(mask) = &request.mask {
        let file = mask.png(Polarity::TransparentChanges);
        if file.len() >= MAX_MASK {
            return Err(unsupported("The mask is too large for this provider"));
        }
        body["mask"] = data("image/png", &file)?;
    }
    Ok(Call {
        path: "v1/images/edits".into(),
        body,
    })
}

pub(super) fn bill(attempt: &mut Attempt, body: &Value) {
    let usage = &body["usage"];
    let cached = usage["input_tokens_details"]["cached_tokens"].as_u64();
    attempt.prompt = usage["input_tokens"].as_u64();
    attempt.receipt.cache_read = cached;
    attempt.receipt.input_tokens = attempt
        .prompt
        .and_then(|input| input.checked_sub(cached.unwrap_or(0)));
    attempt.receipt.output_tokens = usage["output_tokens"].as_u64();
    attempt.receipt.cost_usd = super::super::decimal(&usage["cost"]);
}

pub(super) fn read(attempt: &mut Attempt, body: &Value) -> Made {
    if let Some(model) = body["model"].as_str().filter(|name| name.len() <= 200) {
        attempt.receipt.resolved_model = Some(model.into());
    }
    let Some(data) = body["data"].as_array() else {
        return Made::Unclear;
    };
    if !data.is_empty() {
        attempt.unit("images", &json!(data.len()));
    }
    let picture = |entry: &Value| {
        let bytes = BASE64_STANDARD.decode(entry["b64_json"].as_str()?).ok()?;
        Picture::new(bytes).ok()
    };
    let quality = body["quality"].as_str().map(Into::into);
    Made::of(data.iter().map(picture).collect(), quality)
}
