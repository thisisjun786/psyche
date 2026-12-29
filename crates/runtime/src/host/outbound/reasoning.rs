// SPDX-License-Identifier: MIT
//! Inspect immutable carriers separately from readable provider fields.
use super::{Privacy, blocked};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use psyche_types::{CHATGPT_STATE, Format, Json, ModelError};
use serde::Deserialize;
use serde_json::value::RawValue;

// A gateway that translates Claude to the Responses format carries the signed
// thinking as `<gateway>-claude1:<base64 JSON>`. The label names the gateway and
// is never trusted, so every label gets the same inspection.
pub(super) const MARKER: &str = "-claude1:";
const MASKED_THINKING: &str = "psyche_masked_thinking";

// Borrow the tokens rather than re-encoding an object or resolving duplicate
// keys. Only the selected token can be excluded from the inspection copy.
#[derive(Deserialize)]
struct Item<'a> {
    r#type: Option<String>,
    #[serde(borrow)]
    encrypted_content: Option<&'a RawValue>,
    #[serde(borrow)]
    signature: Option<&'a RawValue>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
    #[serde(borrow)]
    thinking: Option<&'a RawValue>,
    #[serde(borrow)]
    reasoning_content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Thinking {
    r#type: String,
    thinking: String,
    signature: String,
}

/// The encoded part of a signed envelope with a one-word gateway label.
/// The carrier slot and the check for misplaced carriers share this rule, so an
/// accepted envelope cannot pass uninspected elsewhere.
pub(super) fn envelope(value: &str) -> Option<&str> {
    let (label, encoded) = value.split_once(MARKER)?;
    label
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        .then_some(encoded)
}

fn replace(raw: &str, token: &RawValue, value: &str) -> Json {
    let start = token.get().as_ptr() as usize - raw.as_ptr() as usize;
    let mut view = raw.to_owned();
    view.replace_range(start..start + token.get().len(), value);
    Json(view)
}

fn string(token: &RawValue) -> Result<String, ModelError> {
    serde_json::from_str(token.get()).map_err(|_| blocked())
}

impl Privacy<'_> {
    pub(super) fn literal(&self, value: &str) -> Result<(), ModelError> {
        if self.0.iter().any(|s| !s.is_empty() && value.contains(s)) {
            return Err(blocked());
        }
        Ok(())
    }

    // Return true only for a journal-only item to omit from the next request.
    pub(super) fn opaque(
        &self,
        provider: &str,
        raw: &mut Json,
        recording: bool,
    ) -> Result<bool, ModelError> {
        if !raw.0.trim_start().starts_with('{') {
            self.json(raw)?;
            return Ok(false);
        }
        let item: Item = serde_json::from_str(&raw.0).map_err(|_| blocked())?;
        let kind = item.r#type.as_deref();
        let messages = provider == Format::Messages.name();
        let responses = provider == Format::Responses.name() || provider.starts_with(CHATGPT_STATE);

        if kind == Some(MASKED_THINKING) {
            // Only the journal may originate this private representation.
            return if recording { Err(blocked()) } else { Ok(true) };
        }
        if responses && kind == Some("message") {
            // Use the journal's lossless output_text/refusal rewrite before
            // inspecting immutable IDs, annotations and the visible join.
            *raw = self.journal_item(raw, provider)?;
            self.json(raw)?;
            return Ok(false);
        }

        let carrier = match kind {
            Some("thinking") => item.signature,
            Some("redacted_thinking") if messages => item.data,
            Some("reasoning") if responses => item.encrypted_content,
            _ => None,
        };
        let prose = match kind {
            Some("thinking") => item.thinking,
            Some("riya_reasoning") => item.reasoning_content,
            _ => None,
        };
        if let Some(token) = prose {
            let text = string(token)?;
            let masked = self.text(&text)?;
            if text != masked {
                if let Some(signature) = item.signature {
                    self.literal(&string(signature)?)?;
                    // Retain only safe prose in a non-provider journal item.
                    // Never attach an old signature to newly edited text.
                    if recording {
                        raw.0 = serde_json::json!({"type": MASKED_THINKING, "thinking": masked})
                            .to_string();
                    }
                    return Ok(!recording);
                }
                *raw = replace(
                    &raw.0,
                    token,
                    &serde_json::to_string(&masked).map_err(|_| blocked())?,
                );
                self.json(raw)?;
                return Ok(false);
            }
        }
        if let Some(token) = carrier {
            let value = string(token)?;
            // The receiving journal already rejects literal matches in
            // immutable fields with its normal protected-answer outcome.
            // Encoded envelopes need additional inspection before that check.
            let signed = (kind == Some("reasoning"))
                .then(|| envelope(&value))
                .flatten();
            if kind == Some("reasoning") && signed.is_none() && value.contains(MARKER) {
                return Err(blocked());
            }
            if !recording || signed.is_some() {
                self.literal(&value)?;
                self.literals(raw)?;
            }
            if let Some(encoded) = signed {
                self.check_signed_reasoning(encoded)?;
            }
            let view = replace(&raw.0, token, r#""""#);
            if view.0.contains(MARKER) {
                return Err(blocked());
            }
            self.json(&view)?;
        } else {
            if kind == Some("reasoning") && raw.0.contains(MARKER) {
                return Err(blocked());
            }
            self.json(raw)?;
        }
        Ok(false)
    }

    // Some gateways wrap readable, signed thinking inside an otherwise opaque
    // carrier. Keep its envelope validation and inspect the decoded literals.
    fn check_signed_reasoning(&self, encoded: &str) -> Result<(), ModelError> {
        let bytes = STANDARD.decode(encoded).map_err(|_| blocked())?;
        let decoded = String::from_utf8(bytes).map_err(|_| blocked())?;
        if !decoded.trim_start().starts_with('{') {
            return Err(blocked());
        }
        let payload: Thinking = serde_json::from_str(&decoded).map_err(|_| blocked())?;
        if payload.r#type != "thinking" || payload.signature.is_empty() {
            return Err(blocked());
        }
        self.exact(&payload.thinking)?;
        let signature = STANDARD.decode(&payload.signature).map_err(|_| blocked())?;
        // A nested JSON envelope must itself be well formed. Arbitrary
        // binary signatures require no prose or token classification.
        if signature.starts_with(b"{\"") {
            serde_json::from_slice::<&RawValue>(&signature).map_err(|_| blocked())?;
        }
        self.literal(&String::from_utf8_lossy(&signature))?;
        self.literals(&Json(decoded))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_types::{Block, Format};
    use serde_json::json;

    const PREFIX: &str = "gateway-claude1:";

    fn item(body: &str) -> Block {
        labelled(PREFIX, body)
    }

    fn labelled(prefix: &str, body: &str) -> Block {
        let encoded = format!("{prefix}{}", STANDARD.encode(body));
        Block::Opaque {
            provider: Format::Responses.name().into(),
            model: "fixture".into(),
            raw: Json(
                json!({"type":"reasoning","encrypted_content":encoded,"summary":[]}).to_string(),
            ),
        }
    }

    #[test]
    fn signatures_can_contain_an_incidental_token_prefix() {
        for signature in [
            "AP8AeyJabcdefghijklm".to_owned(),
            STANDARD.encode(br#"abc{"label":"note"}"#),
        ] {
            assert!(signature[1..].contains("eyJ"));
            let signed = item(&format!(
                r#"{{"type":"thinking","thinking":"Plan","signature":"{signature}"}}"#
            ));
            let mut blocks = vec![signed.clone()];
            Privacy(&[]).received(&mut blocks).unwrap();
            Privacy(&[]).protect(&mut blocks).unwrap();
            assert_eq!(blocks, [signed]);
            assert!(Privacy(&[signature]).protect(&mut blocks).is_err());
        }
    }

    #[test]
    fn inspect_binary_literals_and_preserve_escaped_carriers() {
        let hidden = ["hidden phrase".to_owned()];
        let signature = STANDARD.encode(b"\xffhidden phrase");
        let body = format!(r#"{{"type":"thinking","thinking":"Plan","signature":"{signature}"}}"#);
        assert!(Privacy(&hidden).received(&mut vec![item(&body)]).is_err());

        let mut signed = item(r#"{"type":"thinking","thinking":"Plan","signature":"c2lnbmVk"}"#);
        if let Block::Opaque { raw, .. } = &mut signed {
            raw.0 = raw.0.replace("eyJ", r"\u0065yJ");
        }
        let mut blocks = vec![signed.clone()];
        Privacy(&[]).received(&mut blocks).unwrap();
        Privacy(&[]).protect(&mut blocks).unwrap();
        assert_eq!(blocks, [signed]);
    }

    #[test]
    fn the_envelope_exception_does_not_extend_to_other_fields_or_providers() {
        let signed = item(r#"{"type":"thinking","thinking":"Plan","signature":"c2lnbmVk"}"#);
        let Block::Opaque { mut raw, .. } = signed.clone() else {
            unreachable!()
        };
        let value: serde_json::Value = serde_json::from_str(&raw.0).unwrap();
        let carrier = value["encrypted_content"].as_str().unwrap();
        assert!(
            Privacy(&[carrier.to_owned()])
                .received(&mut vec![signed.clone()])
                .is_err()
        );
        assert!(
            Privacy(&["c2lnbmVk".to_owned()])
                .protect(&mut vec![signed.clone()])
                .is_err()
        );
        let mut other = signed;
        if let Block::Opaque { provider, .. } = &mut other {
            *provider = Format::Messages.name().into();
        }
        assert!(Privacy(&[]).protect(&mut vec![other.clone()]).is_err());
        if let Block::Opaque { raw, .. } = &mut other {
            raw.0 = raw.0.replace("gateway", r"\u0067ateway");
        }
        assert!(Privacy(&[]).protect(&mut vec![other]).is_err());
        raw.0 =
            json!({"type":"reasoning","encrypted_content":carrier,"summary":[carrier]}).to_string();
        assert!(
            Privacy(&[])
                .opaque(Format::Responses.name(), &mut raw, false)
                .is_err()
        );
    }

    #[test]
    fn generic_json_rejects_misplaced_carriers_with_or_without_escapes() {
        let encoded = STANDARD
            .encode(br#"{"type":"thinking","thinking":"hidden phrase","signature":"c2lnbmVk"}"#);
        let privacy = Privacy(&["hidden phrase".into()]);
        for prefix in [PREFIX, r"\u0067ateway-claude1:", "other_hub.v2-claude1:"] {
            let args = Json(format!(r#"{{"value":"{prefix}{encoded}","value":"ok"}}"#));
            assert!(privacy.json(&args).is_err());
            let mut blocks = vec![Block::Call {
                id: "call".into(),
                item_id: None,
                tool: "example".into(),
                args,
            }];
            assert!(privacy.received(&mut blocks).is_err());
            assert!(privacy.protect(&mut blocks).is_err());
        }
    }

    #[test]
    fn every_gateway_label_gets_the_same_inspection() {
        let privacy = Privacy(&["hidden phrase".into()]);
        for prefix in [
            PREFIX,
            "Hub-claude1:",
            "other_hub.v2-claude1:",
            "a hub/1-claude1:",
            "-claude1:",
        ] {
            let safe = labelled(
                prefix,
                r#"{"type":"thinking","thinking":"Plan","signature":"c2lnbmVk"}"#,
            );
            let mut blocks = vec![safe.clone()];
            privacy.received(&mut blocks).unwrap();
            privacy.protect(&mut blocks).unwrap();
            assert_eq!(blocks, [safe]);
            for body in [
                r#"{"type":"thinking","thinking":"hidden phrase","signature":"c2lnbmVk"}"#,
                r#"{"type":"thinking","thinking":"Plan","signature":""}"#,
                "corrupt",
            ] {
                let mut blocks = vec![labelled(prefix, body)];
                assert!(privacy.received(&mut blocks).is_err());
                assert!(privacy.protect(&mut blocks).is_err());
            }
        }
    }

    #[test]
    fn an_accepted_label_is_refused_outside_its_slot() {
        let body = r#"{"type":"thinking","thinking":"Plan","signature":"c2lnbmVk"}"#;
        let privacy = Privacy(&[]);
        for (prefix, accepted) in [
            (PREFIX, true),
            ("other_hub.v2-claude1:", true),
            ("-claude1:", true),
            ("a hub-claude1:", false),
            ("hub/1-claude1:", false),
        ] {
            let mut blocks = vec![labelled(prefix, body)];
            assert_eq!(privacy.received(&mut blocks).is_ok(), accepted);
            assert_eq!(privacy.protect(&mut blocks).is_ok(), accepted);
            let moved = json!({"value": format!("{prefix}{}", STANDARD.encode(body))});
            assert_eq!(privacy.json(&Json(moved.to_string())).is_err(), accepted);
        }
    }

    #[test]
    fn reject_hidden_or_malformed_signed_data_before_record_and_replay() {
        let hidden = ["hidden phrase".to_owned()];
        for body in [
            r#"{"type":"thinking","thinking":"hidden\u0020phrase","signature":"c2lnbmVk"}"#,
            r#"{"type":"thinking","thinking":"password: spring882","signature":"c2lnbmVk"}"#,
            r#"{"type":"thinking","thinking":"ok","signature":"c2lnbmVk","extra":"data"}"#,
            r#"{"type":"thinking","thinking":"ok","thinking":"ok","signature":"c2lnbmVk"}"#,
            r#"{"type":"thinking","thinking":"ok","signature":"bad.data"}"#,
            r#"{"type":"thinking","thinking":"ok","signature":"eyJabcdefghijklmAP8A"}"#,
            r#"{"type":"thinking","thinking":"ok","signature":"c2lnbmVk""#,
            r#"["thinking","ok","c2lnbmVk"]"#,
        ] {
            let mut blocks = vec![item(body)];
            assert!(Privacy(&hidden).received(&mut blocks).is_err());
            assert!(Privacy(&hidden).protect(&mut blocks).is_err());
        }
    }
}

#[cfg(test)]
mod zones {
    use super::*;
    use psyche_types::{Block, Format};

    fn opaque(format: Format, raw: &str) -> Block {
        Block::Opaque {
            provider: format.name().into(),
            model: "fixture".into(),
            raw: Json(raw.into()),
        }
    }

    #[test]
    fn machine_fields_only_check_registered_values() {
        let token = ["ghp_", "1234567890ABCDE"].concat();
        for block in [
            Block::Image {
                mime: "image/png".into(),
                base64: token.clone(),
            },
            opaque(
                Format::Messages,
                &format!(r#"{{"type":"thinking","thinking":"safe","signature":"{token}"}}"#),
            ),
            opaque(
                Format::Messages,
                &format!(r#"{{"type":"redacted_thinking","data":"{token}"}}"#),
            ),
            opaque(
                Format::Responses,
                &format!(r#"{{"type":"reasoning","encrypted_content":"{token}","summary":[]}}"#),
            ),
            Block::Opaque {
                provider: format!("{CHATGPT_STATE}0123456789abcdef"),
                model: "fixture".into(),
                raw: Json(format!(
                    r#"{{"type":"reasoning","encrypted_content":"{token}","summary":[]}}"#
                )),
            },
        ] {
            let mut blocks = vec![block.clone()];
            Privacy(&[]).received(&mut blocks).unwrap();
            Privacy(&[]).protect(&mut blocks).unwrap();
            assert_eq!(blocks, [block]);
            let hidden = ["34567890".into()];
            let mut received = blocks.clone();
            let privacy = Privacy(&hidden);
            assert!(
                privacy.received(&mut received).is_err()
                    || privacy.journal_block(received.remove(0)).is_err()
            );
            assert!(Privacy(&hidden).protect(&mut blocks).is_err());
        }
    }

    #[test]
    fn readable_items_are_masked_before_the_structural_check() {
        let hidden = ["violet meadow".into()];
        let raw = r#"{ "type":"message","role":"assistant","content":[{"type":"output_text","text":"a violet\u0020meadow"},{"type":"refusal","refusal":"password: spring882"}] }"#;
        let mut blocks = vec![opaque(Format::Responses, raw)];
        Privacy(&hidden).received(&mut blocks).unwrap();
        assert_eq!(
            crate::live::visible(&mut blocks, String::new()),
            "a «redacted-secret»"
        );
        Privacy(&hidden).protect(&mut blocks).unwrap();
        let Block::Opaque { raw, .. } = &blocks[0] else {
            unreachable!()
        };
        assert_eq!(raw.0.matches("«redacted-secret»").count(), 2);
        assert!(!raw.0.contains("violet") && !raw.0.contains("spring882"));
    }

    #[test]
    fn bare_numbers_in_tool_arguments_are_not_payment_data() {
        let mut blocks = vec![Block::Call {
            id: "call".into(),
            item_id: None,
            tool: "calc".into(),
            args: Json(r#"{"n":4111111111111111}"#.into()),
        }];
        let original = blocks.clone();
        psyche_record::mask_received_fields(&mut blocks, &[]).unwrap();
        assert_eq!(blocks, original);
        assert_eq!(
            Privacy(&[]).journal_block(blocks[0].clone()).unwrap(),
            original[0]
        );
        Privacy(&[]).received(&mut blocks).unwrap();
        Privacy(&[]).protect(&mut blocks).unwrap();
        let Block::Call { args, .. } = &mut blocks[0] else {
            unreachable!()
        };
        args.0 = r#"{"billing":4111111111111111}"#.into();
        assert!(Privacy(&[]).protect(&mut blocks).is_err());
        psyche_record::mask_received_fields(&mut blocks, &[]).unwrap();
        assert!(
            matches!(&blocks[0], Block::Call { args, .. } if args.0 == psyche_record::MASKED_ARGUMENTS)
        );
    }
}
