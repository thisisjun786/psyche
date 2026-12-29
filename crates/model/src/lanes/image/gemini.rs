// SPDX-License-Identifier: MIT
use super::{Attempt, Call, Encoded, unsupported};
use base64::{Engine, prelude::BASE64_STANDARD};
use psyche_outlets::image::{Frame, ImageRequest, ImageResult, Picture, Polarity};
use serde_json::{Value, json};

/// Pins the shape of requests and answers.
pub(super) const REVISION: &str = "2026-05-20";
const MAX_INPUTS: usize = 14;

pub(super) fn encode(model: &str, prompt: &str, request: &ImageRequest) -> Encoded {
    if request.count != 1 {
        return Err(unsupported("This provider makes one picture at a time"));
    }
    if request.quality.is_some() {
        return Err(unsupported("This provider has no quality setting"));
    }
    if request.mask.is_some() && !model.starts_with("gemini-nano-banana-3") {
        return Err(unsupported("This Gemini model does not take a mask"));
    }
    let mut input = Vec::new();
    let mut add = |mime: &str, bytes: &[u8], role: Option<&str>| {
        let mut part = json!({
            "type":"image","mime_type":mime,"data":BASE64_STANDARD.encode(bytes),
        });
        if let Some(role) = role {
            part["annotations"] = json!([{"type":"image_metadata","reference_type":role}]);
        }
        input.push(part);
    };
    if let Some(base) = &request.base {
        let role = request.mask.as_ref().map(|_| "base_image");
        add(base.mime(), base.bytes(), role);
    }
    if let Some(mask) = &request.mask {
        let file = mask.png(Polarity::WhiteChanges);
        add("image/png", &file, Some("mask"));
    }
    for picture in &request.references {
        add(picture.mime(), picture.bytes(), None);
    }
    if input.len() > MAX_INPUTS {
        return Err(unsupported("This provider takes at most fourteen pictures"));
    }
    input.push(json!({"type":"text","text":prompt}));
    let mut format = json!({"type":"image","mime_type":"image/png"});
    match request.frame {
        Frame::Auto => {}
        Frame::Aspect { width, height } => {
            format["aspect_ratio"] = json!(format!("{width}:{height}"));
        }
        Frame::Size { .. } => {
            return Err(unsupported("This provider takes a ratio instead of a size"));
        }
    }
    Ok(Call {
        path: "v1beta/interactions".into(),
        body: json!({
            "model":model,"input":input,
            "response_format":format,"store":false,
        }),
    })
}

pub(super) fn read(attempt: &mut Attempt, body: &Value) -> Option<ImageResult> {
    let usage = &body["usage"];
    attempt.receipt.input_tokens = usage["total_input_tokens"].as_u64();
    attempt.receipt.output_tokens = usage["total_output_tokens"].as_u64();
    if let Some(model) = body["model"].as_str().filter(|name| name.len() <= 200) {
        attempt.receipt.resolved_model = Some(model.into());
    }
    let steps = body["steps"].as_array()?.iter();
    let parts = steps
        .filter(|step| step["type"] == "model_output")
        .filter_map(|step| step["content"].as_array())
        .flatten();
    let pictures: Option<Vec<_>> = parts
        .filter(|part| part["type"] == "image")
        .map(|part| {
            let bytes = BASE64_STANDARD.decode(part["data"].as_str()?).ok()?;
            Picture::new(bytes).ok()
        })
        .collect();
    let pictures = pictures.filter(|pictures| !pictures.is_empty())?;
    attempt.unit("images", &json!(pictures.len()));
    Some(ImageResult {
        pictures,
        quality: None,
    })
}
