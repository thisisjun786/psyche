// SPDX-License-Identifier: AGPL-3.0-only
//! A `multipart/form-data` body with one recording.
use psys_outlets::voice::VoiceError;
use reqwest::{RequestBuilder, header::CONTENT_TYPE};

/// Names and values are written as they are, so they must not come from a
/// person or a provider.
pub(super) fn upload(
    request: RequestBuilder,
    fields: &[(&str, &str)],
    (name, mime): (&str, &str),
    audio: &[u8],
) -> Result<RequestBuilder, VoiceError> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| VoiceError::Unavailable)?;
    let boundary = format!("psyche-{}", base16ct::lower::encode_string(&random));
    let mut body = Vec::with_capacity(audio.len() + 1024);
    for (field, value) in fields {
        body.extend(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n")
                .into_bytes(),
        );
    }
    body.extend(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: {mime}\r\n\r\n")
            .into_bytes(),
    );
    body.extend(audio);
    body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    Ok(request
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body))
}

/// Whether this is a language code that can stand in a form.
pub(super) fn language(code: &str) -> bool {
    (2..=10).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
