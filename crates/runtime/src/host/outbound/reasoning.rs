// SPDX-License-Identifier: MIT
use super::{Privacy, blocked};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use psyche_types::{Json, ModelError};
use serde::Deserialize;

const PREFIX: &str = "magpie-claude1:";

#[derive(Deserialize)]
struct Item<'a> {
    r#type: String,
    #[serde(borrow)]
    encrypted_content: &'a serde_json::value::RawValue,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Thinking {
    r#type: String,
    thinking: String,
    signature: String,
}

impl Privacy<'_> {
    // A base64 JSON object starts like a token. Inspect the signed payload
    // and the rest of the item separately, never rewriting the replay bytes.
    pub(super) fn check_magpie_reasoning(&self, raw: &Json) -> Result<bool, ModelError> {
        if !raw.0.trim_start().starts_with('{') {
            return Ok(false);
        }
        let Ok(item) = serde_json::from_str::<Item>(&raw.0) else {
            return Ok(false);
        };
        let token = item.encrypted_content.get();
        if item.r#type != "reasoning" || !token.starts_with('"') {
            return Ok(false);
        }
        let carrier: String = serde_json::from_str(token).map_err(|_| blocked())?;
        let Some(encoded) = carrier.strip_prefix(PREFIX) else {
            return Ok(false);
        };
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
        // Base64 can contain a token-like substring regardless of the decoded bytes.
        // Require canonical base64, check text if present, and always check
        // configured literals in both the envelope and its original carrier.
        let signature = STANDARD.decode(&payload.signature).map_err(|_| blocked())?;
        let text = String::from_utf8_lossy(&signature);
        self.exact(&text.replace('\0', ""))?;
        if payload.signature.starts_with("eyJ") {
            self.exact(&payload.signature)?;
        } else {
            // Ignore only interior JWT markers in the signature's
            // inspection copy. The original still gets the literal check.
            self.exact(&payload.signature.replace("eyJ", "eyX"))?;
        }
        self.literals(&Json(decoded))?;
        self.literals(raw)?;
        // The borrowed token locates exactly this field, even if the same
        // bytes occur in a summary or another protected field.
        let start = token.as_ptr() as usize - raw.0.as_ptr() as usize;
        let mut view = raw.clone();
        view.0.replace_range(start + 1..start + token.len() - 1, "");
        self.json(&view)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psyche_types::{Block, Format};
    use serde_json::json;

    fn item(body: &str) -> Block {
        let encoded = format!("{PREFIX}{}", STANDARD.encode(body));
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
        assert!(Privacy(&[]).protect(&mut vec![other]).is_err());
        raw.0 =
            json!({"type":"reasoning","encrypted_content":carrier,"summary":[carrier]}).to_string();
        assert!(Privacy(&[]).check_magpie_reasoning(&raw).is_err());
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
        Block::Opaque { provider: format.name().into(), model: "fixture".into(), raw: Json(raw.into()) }
    }

    #[test]
    fn machine_fields_only_check_registered_values() {
        let token = ["ghp_", "1234567890ABCDE"].concat();
        for block in [
            Block::Image { mime: "image/png".into(), base64: token.clone() },
            opaque(Format::Messages, &format!(r#"{{"type":"thinking","thinking":"safe","signature":"{token}"}}"#)),
            opaque(Format::Messages, &format!(r#"{{"type":"redacted_thinking","data":"{token}"}}"#)),
            opaque(Format::Responses, &format!(r#"{{"type":"reasoning","encrypted_content":"{token}","summary":[]}}"#)),
        ] {
            let mut blocks = vec![block.clone()];
            Privacy(&[]).received(&mut blocks).unwrap();
            Privacy(&[]).protect(&mut blocks).unwrap();
            assert_eq!(blocks, [block]);
            let hidden = ["34567890".into()];
            assert!(Privacy(&hidden).received(&mut blocks.clone()).is_err());
            assert!(Privacy(&hidden).protect(&mut blocks).is_err());
        }
    }

    #[test]
    fn readable_items_are_masked_before_the_structural_check() {
        let hidden = ["violet meadow".into()];
        let raw = r#"{ "type":"message","role":"assistant","content":[{"type":"output_text","text":"a violet\u0020meadow"},{"type":"refusal","refusal":"password: spring882"}] }"#;
        let mut blocks = vec![opaque(Format::Responses, raw)];
        Privacy(&hidden).received(&mut blocks).unwrap();
        assert_eq!(crate::live::visible(&mut blocks, String::new()), "a «redacted-secret»");
        Privacy(&hidden).protect(&mut blocks).unwrap();
        let Block::Opaque { raw, .. } = &blocks[0] else { unreachable!() };
        assert_eq!(raw.0.matches("«redacted-secret»").count(), 2);
        assert!(!raw.0.contains("violet") && !raw.0.contains("spring882"));
    }

    #[test]
    fn bare_numbers_in_tool_arguments_are_not_payment_data() {
        let mut blocks = vec![Block::Call { id: "call".into(), item_id: None, tool: "calc".into(), args: Json(r#"{"n":4111111111111111}"#.into()) }];
        Privacy(&[]).received(&mut blocks).unwrap();
        Privacy(&[]).protect(&mut blocks).unwrap();
        let Block::Call { args, .. } = &mut blocks[0] else { unreachable!() };
        args.0 = r#"{"billing":4111111111111111}"#.into();
        assert!(Privacy(&[]).protect(&mut blocks).is_err());
    }
}
