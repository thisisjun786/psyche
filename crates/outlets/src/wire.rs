// SPDX-License-Identifier: AGPL-3.0-only
//! Deterministic request bytes from the recorded conversation. Nothing here
//! sends them. A gateway names the [`Dialect`] of the route it chose.
use crate::{delayed::DelayedWork, media};
use psys_types::*;
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::fmt::Write;

fn field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

/// Salt is fixed per installation. A private run shares its lane's account.
pub fn affinity(request: &Request, salt: &[u8]) -> String {
    let mut hash = Sha256::new();
    field(&mut hash, salt);
    match &request.affinity {
        Affinity::Session(session) => {
            field(&mut hash, b"session");
            for part in [
                session.owner.product(),
                session.owner.person(),
                session.owner.agent(),
                &session.name,
            ] {
                field(&mut hash, part.as_bytes());
            }
        }
        Affinity::Lane(lane) => {
            field(&mut hash, b"lane");
            field(&mut hash, lane.0.as_bytes());
        }
    }
    base16ct::lower::encode_string(&hash.finalize())
}

fn sorted_tools(request: &Request) -> Vec<&Tool> {
    let mut tools: Vec<_> = request.tools.iter().collect();
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    tools
}

/// Sessions with the same stable instructions and tools share this key.
pub fn cache_key(request: &Request) -> String {
    shared_key(request, &sorted_tools(request))
}

/// The same for delayed work, whose kind of question is named by its
/// instructions alone. `None` without any, as nothing would be shared.
pub fn delayed_cache_key(work: &DelayedWork) -> Option<String> {
    (!work.instructions.is_empty())
        .then(|| key_of(["delayed", &work.model, &work.instructions], &[]))
}

fn shared_key(request: &Request, tools: &[&Tool]) -> String {
    let front = [
        &*request.lane.0,
        &request.model,
        &request.instructions.fixed,
    ];
    key_of(front, tools)
}

fn key_of(front: [&str; 3], tools: &[&Tool]) -> String {
    let mut hash = Sha256::new();
    for value in front {
        field(&mut hash, value.as_bytes());
    }
    for tool in tools {
        for value in [&tool.name, &tool.about, &tool.schema.0] {
            field(&mut hash, value.as_bytes());
        }
    }
    base16ct::lower::encode_string(&hash.finalize())
}

/// Hash only through the final message, excluding the closing array and object.
pub fn front(wire: &Wire) -> (usize, [u8; 32]) {
    let len = wire.ends.last().copied().unwrap_or_default();
    (len, Sha256::digest(&wire.plain[..len]).into())
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).expect("serializing a string cannot fail")
}

// Validate a single JSON value without changing even its outer whitespace.
fn raw(json: &Json) -> Result<&str, ModelError> {
    serde_json::from_str::<&RawValue>(&json.0)
        .map_err(|e| ModelError::Fatal(format!("invalid recorded JSON: {e}")))?;
    Ok(&json.0)
}

/// Who reads the encoded request.
#[derive(Clone, Copy)]
pub enum Dialect<'a> {
    Direct,
    /// A provider's official client. It takes the instructions from their own
    /// field and arranges its request itself.
    Client,
    /// Translated to Chat Completions. Names the owner of opaque reasoning.
    Chat(&'a str),
    /// A ChatGPT subscription. Holds the account tag chosen by the gateway.
    ChatGpt(&'a str),
}

impl Dialect<'_> {
    /// Whether an opaque block still means something to this reader.
    fn accepts(self, provider: &str, format: Format, raw: &Json) -> bool {
        match self {
            Self::Direct | Self::Client => provider == format.name(),
            Self::Chat(route) => provider == format.name() || provider == route,
            // Only the account that produced encrypted reasoning can read it.
            Self::ChatGpt(tag) => {
                provider.strip_prefix(CHATGPT_STATE) == Some(tag)
                    || provider == format.name() && kind(raw).as_deref() != Some("reasoning")
            }
        }
    }
}

fn kind(raw: &Json) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Kind {
        r#type: String,
    }
    serde_json::from_str::<Kind>(&raw.0)
        .ok()
        .map(|item| item.r#type)
}

/// An item ID ties a message to reasoning that may since have been dropped.
pub fn without_id(raw: &str) -> Result<String, ModelError> {
    let mut item: Value = serde_json::from_str(raw)
        .map_err(|e| ModelError::Fatal(format!("invalid recorded JSON: {e}")))?;
    if let Some(fields) = item.as_object_mut() {
        fields.remove("id");
    }
    Ok(item.to_string())
}

// The provider accepts at most 64 characters.
fn account_cache_key(shared: &str, tag: &str) -> String {
    format!("{}-{tag}", &shared[..40])
}

const MARK: &str = r#","cache_control":{"type":"ephemeral"}"#;

fn messages_header(
    out: &mut String,
    marks: &mut Vec<usize>,
    r: &Request,
    tools: &[&Tool],
    affinity: &str,
) -> Result<(), ModelError> {
    write!(
        out,
        r#","max_tokens":{},"metadata":{{"user_id":{}}}"#,
        r.max_output,
        quote(affinity)
    )
    .unwrap();
    // Automatic caching moves the tail on the provider side.
    marks.push(out.len());
    let mut config = Vec::new();
    if r.effort == "none" {
        out.push_str(r#","thinking":{"type":"disabled"}"#);
    } else {
        if let Some(thinking) = &r.thinking {
            write!(out, r#","thinking":{}"#, raw(thinking)?).unwrap();
        }
        if !r.effort.is_empty() {
            config.push(format!(r#""effort":{}"#, quote(&r.effort)));
        }
    }
    if let Some(shape) = &r.shape {
        config.push(format!(
            r#""format":{{"type":"json_schema","schema":{}}}"#,
            raw(&shape.schema)?
        ));
    }
    if !config.is_empty() {
        write!(out, r#","output_config":{{{}}}"#, config.join(",")).unwrap();
    }
    out.push_str(r#","tools":["#);
    for (i, tool) in tools.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write!(
            out,
            r#"{{"name":{},"description":{},"input_schema":{}}}"#,
            quote(&tool.name),
            quote(&tool.about),
            raw(&tool.schema)?
        )
        .unwrap();
        if i + 1 == tools.len() {
            marks.push(out.len() - 1);
        }
    }
    out.push_str(r#"],"system":["#);
    if !r.instructions.fixed.is_empty() {
        write!(
            out,
            r#"{{"type":"text","text":{}}}"#,
            quote(&r.instructions.fixed)
        )
        .unwrap();
        marks.push(out.len() - 1);
    }
    if !r.instructions.session.is_empty() {
        if !r.instructions.fixed.is_empty() {
            out.push(',');
        }
        out.push_str(&json!({"type":"text","text":r.instructions.session}).to_string());
    }
    out.push_str(r#"],"messages":["#);
    Ok(())
}

// Responses strict mode requires every declared property at every level.
// Preserve optional fields on the wire. The private host still validates
// the answer against the original schema.
fn has_optional_fields(schema: &Value) -> bool {
    if let Some(properties) = schema["properties"].as_object() {
        let required = schema["required"].as_array();
        if properties.iter().any(|(key, sub)| {
            !required.is_some_and(|list| list.iter().any(|name| name == key))
                || has_optional_fields(sub)
        }) {
            return true;
        }
    }
    schema.get("items").is_some_and(has_optional_fields)
}

fn responses_header(
    out: &mut String,
    r: &Request,
    tools: &[&Tool],
    dialect: Dialect,
) -> Result<(), ModelError> {
    // Account affinity travels in transport headers for Responses.
    out.push_str(r#","store":false"#);
    if r.effort != "none" {
        out.push_str(r#","include":["reasoning.encrypted_content"]"#);
    }
    let shared = shared_key(r, tools);
    let key = match dialect {
        Dialect::ChatGpt(tag) => account_cache_key(&shared, tag),
        _ => shared,
    };
    write!(
        out,
        r#","max_output_tokens":{},"prompt_cache_key":"{key}""#,
        r.max_output,
    )
    .unwrap();
    // Disabling thinking overrides a budget, as it does for Messages.
    let budget = crate::thinking::budget(r.thinking.as_ref()).filter(|_| r.effort != "none");
    if let Some(tokens) = budget {
        // Only the Chat Completions translation can carry a budget.
        if !matches!(dialect, Dialect::Chat(_)) {
            return Err(ModelError::Fatal(
                "OpenAI Responses does not accept a thinking token budget".into(),
            ));
        }
        write!(out, r#","reasoning":{{"max_tokens":{tokens}}}"#).unwrap();
    } else if !r.effort.is_empty() {
        write!(out, r#","reasoning":{{"effort":{}}}"#, quote(&r.effort)).unwrap();
    }
    if let Some(shape) = &r.shape {
        write!(
            out,
            r#","text":{{"format":{{"type":"json_schema","name":{},"strict":{},"schema":{}}}}}"#,
            quote(&shape.name),
            !has_optional_fields(
                &serde_json::from_str(&shape.schema.0)
                    .map_err(|e| ModelError::Fatal(format!("invalid recorded JSON: {e}")))?
            ),
            shape.schema.0
        )
        .unwrap();
    }
    out.push_str(r#","tools":["#);
    for (i, tool) in tools.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        // Left out, the provider may turn strict mode on. The model then has to
        // fill in every optional argument, for example with an empty string.
        write!(
            out,
            r#"{{"type":"function","name":{},"description":{},"strict":false,"parameters":{}}}"#,
            quote(&tool.name),
            quote(&tool.about),
            raw(&tool.schema)?
        )
        .unwrap();
    }
    let instructions = [
        r.instructions.fixed.as_str(),
        r.instructions.session.as_str(),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
    if matches!(dialect, Dialect::ChatGpt(_)) {
        // Newer models place top-level instructions after the input, where
        // they cannot start a shared cache prefix. Send them first instead.
        out.push_str(r#"],"instructions":"","input":["#);
        if !instructions.is_empty() {
            out.push_str(
                &json!({"type":"message","role":"developer","content":[{"type":"input_text","text":instructions}]})
                    .to_string(),
            );
        }
        return Ok(());
    }
    if matches!(dialect, Dialect::Direct) && crate::thinking::instructions_come_last(&r.model) {
        // Stable text first, so that sessions share it. A provider caches up
        // to the end of a message, so the session's own text is a second one.
        out.push_str(r#"],"input":["#);
        let parts = [&r.instructions.fixed, &r.instructions.session];
        for (i, text) in parts.into_iter().filter(|s| !s.is_empty()).enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(
                &json!({"type":"message","role":"developer","content":[{"type":"input_text","text":text}]})
                    .to_string(),
            );
        }
        return Ok(());
    }
    write!(
        out,
        r#"],"instructions":{},"input":["#,
        quote(&instructions)
    )
    .unwrap();
    Ok(())
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
    }
}

// Escape only literal boundaries in the model's copy, leaving code and markup intact.
fn tool_output(text: &str) -> String {
    const OPEN: &str = "<<<TOOL_OUTPUT_DATA_ONLY>>>";
    const CLOSE: &str = "<<<END_TOOL_OUTPUT_DATA_ONLY>>>";
    let mut out = String::with_capacity(OPEN.len() + text.len() + CLOSE.len() + 2);
    out.push_str(OPEN);
    out.push('\n');
    let mut start = 0;
    for (i, _) in text.match_indices('<') {
        if text[i..].starts_with(OPEN) || text[i..].starts_with(CLOSE) {
            out.push_str(&text[start..i]);
            out.push_str("&lt;");
            start = i + 1;
        }
    }
    out.push_str(&text[start..]);
    out.push('\n');
    out.push_str(CLOSE);
    out
}

/// The runtime puts text in place of what a model cannot take. Anything that
/// still gets here must not fail a whole conversation.
fn absent(file: &FileRef, loaded: bool) -> Block {
    let why = if loaded {
        media::Absent::Unsupported
    } else {
        media::Absent::Missing
    };
    Block::Text(media::placeholder(file, why))
}

/// One block in the Messages format.
pub fn messages_block(block: &Block) -> Result<String, ModelError> {
    Ok(match block {
        Block::Text(text) => json!({"type":"text","text":text}).to_string(),
        Block::Media { file, data } => {
            let kind = match (media::Kind::of(&file.mime), data) {
                (Some(media::Kind::Image), Some(_)) => "image",
                (Some(media::Kind::Pdf), Some(_)) => "document",
                _ => return messages_block(&absent(file, data.is_some())),
            };
            json!({"type":kind,"source":{"type":"base64","media_type":file.mime,"data":data.as_deref()}})
                .to_string()
        }
        Block::Call { id, tool, args, .. } => format!(
            r#"{{"type":"tool_use","id":{},"name":{},"input":{}}}"#,
            quote(id),
            quote(tool),
            raw(args)?
        ),
        Block::Result { id, text, error } => {
            json!({"type":"tool_result","tool_use_id":id,"content":tool_output(text),"is_error":error})
                .to_string()
        }
        Block::Opaque { raw: item, .. } => raw(item)?.to_owned(),
    })
}

/// One block in the Responses format.
pub fn responses_block(block: &Block) -> Result<String, ModelError> {
    Ok(match block {
        Block::Text(text) => json!({"type":"input_text","text":text}).to_string(),
        Block::Media { file, data } => {
            let url = data
                .as_ref()
                .map(|data| format!("data:{};base64,{data}", file.mime));
            match (media::Kind::of(&file.mime), url) {
                (Some(media::Kind::Image), Some(url)) => {
                    json!({"type":"input_image","image_url":url}).to_string()
                }
                (Some(media::Kind::Pdf), Some(url)) => {
                    json!({"type":"input_file","filename":file.name,"file_data":url}).to_string()
                }
                (Some(media::Kind::Audio), Some(url)) => {
                    json!({"type":"input_audio","audio_url":url}).to_string()
                }
                (_, url) => responses_block(&absent(file, url.is_some()))?,
            }
        }
        Block::Call {
            id,
            item_id,
            tool,
            args,
        } => {
            let mut call =
                json!({"type":"function_call","call_id":id,"name":tool,"arguments":raw(args)?});
            if let Some(item_id) = item_id {
                call["id"] = json!(item_id);
            }
            call.to_string()
        }
        Block::Result { id, text, .. } => {
            json!({"type":"function_call_output","call_id":id,"output":tool_output(text)})
                .to_string()
        }
        Block::Opaque { raw: item, .. } => raw(item)?.to_owned(),
    })
}

fn flush_content(items: &mut Vec<String>, content: &mut Vec<String>, role: Role) {
    if !content.is_empty() {
        items.push(format!(
            r#"{{"role":"{}","content":[{}]}}"#,
            role_name(role),
            content.join(",")
        ));
        content.clear();
    }
}

/// Only visible assistant text survives migration from a Responses output item.
pub fn visible_text(item: &Json) -> Vec<Block> {
    let Ok(value) = serde_json::from_str::<Value>(&item.0) else {
        return vec![];
    };
    if value["type"] != "message" || value["role"] != "assistant" {
        return vec![];
    }
    value["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| part["type"] == "output_text")
        .filter_map(|part| part["text"].as_str().map(|s| Block::Text(s.into())))
        .collect()
}

/// The caller supplies the frozen account affinity and clears provider call
/// item IDs when migrating history to another model.
pub fn wire(request: &Request, format: Format, affinity: &str) -> Result<Wire, ModelError> {
    wire_after(request, format, affinity, None)
}

/// Preserve the previous automatic tail beyond the provider's 20-position
/// window. Pass no previous receipt on reset. Verify both boundary and bytes.
pub fn wire_after(
    request: &Request,
    format: Format,
    affinity: &str,
    prior: Option<&Receipt>,
) -> Result<Wire, ModelError> {
    encode(request, format, affinity, prior, Dialect::Direct)
}

/// Encode for the reader that a gateway selected.
pub fn encode(
    request: &Request,
    format: Format,
    affinity: &str,
    prior: Option<&Receipt>,
    dialect: Dialect,
) -> Result<Wire, ModelError> {
    let tools = sorted_tools(request);
    let mut marks = Vec::new();
    let mut out = format!(r#"{{"model":{},"stream":true"#, quote(&request.model));
    match format {
        Format::Messages => messages_header(&mut out, &mut marks, request, &tools, affinity)?,
        Format::Responses => responses_header(&mut out, request, &tools, dialect)?,
    }
    let subscription = matches!(dialect, Dialect::ChatGpt(_));
    let mut ends = Vec::with_capacity(request.messages.len());
    let mut last = None;
    let mut anchor = None;
    for message in &request.messages {
        let mut items = Vec::new();
        let mut content = Vec::new();
        let mut trailing = 0;
        let mut eligible = false;
        let mut append = |block: &Block| -> Result<(), ModelError> {
            match format {
                Format::Messages => {
                    let encoded = messages_block(block)?;
                    let cacheable = match block {
                        Block::Text(text) => !text.is_empty(),
                        Block::Media { .. } => message.role == Role::User,
                        Block::Call { .. } | Block::Result { .. } => true,
                        Block::Opaque { .. } => false,
                    };
                    if cacheable {
                        eligible = true;
                        trailing = 0
                    } else {
                        trailing += encoded.len() + 1
                    }
                    content.push(encoded)
                }
                Format::Responses if matches!(block, Block::Text(_) | Block::Media { .. }) => {
                    content.push(match block {
                        Block::Text(text) if subscription && message.role == Role::Assistant => {
                            json!({"type":"output_text","text":text}).to_string()
                        }
                        _ => responses_block(block)?,
                    });
                }
                Format::Responses if subscription => {
                    flush_content(&mut items, &mut content, message.role);
                    items.push(match block {
                        Block::Call { tool, id, args, .. } => {
                            json!({"type":"function_call","call_id":id,"name":tool,"arguments":raw(args)?})
                                .to_string()
                        }
                        Block::Opaque { raw: item, .. }
                            if kind(item).as_deref() == Some("message") =>
                        {
                            without_id(raw(item)?)?
                        }
                        _ => responses_block(block)?,
                    });
                }
                Format::Responses => {
                    flush_content(&mut items, &mut content, message.role);
                    items.push(responses_block(block)?);
                }
            }
            Ok(())
        };
        for block in &message.blocks {
            if let Block::Opaque {
                provider,
                model,
                raw,
            } = block
                && (model != &request.model || !dialect.accepts(provider, format, raw))
            {
                if provider == Format::Responses.name() {
                    for text in visible_text(raw) {
                        append(&text)?;
                    }
                }
                continue;
            }
            append(block)?;
        }
        flush_content(&mut items, &mut content, message.role);
        if items.is_empty() {
            continue;
        }
        if !out.ends_with('[') {
            out.push(',');
        }
        out.push_str(&items.join(","));
        ends.push(out.len());
        if eligible {
            // Last block's closing brace, before ]}, minus later blocks and commas.
            last = Some(out.len() - 3 - trailing);
        }
        if let Some(receipt) = prior
            && format == Format::Messages
            && receipt.format == format
            && receipt.front_len == out.len()
            && Sha256::digest(out.as_bytes())[..] == receipt.front
        {
            anchor = last;
        }
    }
    if let Some(position) = anchor
        && Some(position) != last
    {
        marks.push(position)
    }
    out.push_str("]}");
    // Insert only our own marks. Recorded JSON can contain identically named fields.
    let plain = out.into_bytes();
    let mut bytes = Vec::with_capacity(plain.len() + marks.len() * MARK.len());
    let mut start = 0;
    for &position in &marks {
        bytes.extend_from_slice(&plain[start..position]);
        bytes.extend_from_slice(MARK.as_bytes());
        start = position;
    }
    bytes.extend_from_slice(&plain[start..]);
    Ok(Wire {
        bytes,
        plain,
        ends,
        marks,
        once: matches!(request.affinity, Affinity::Lane(_)),
    })
}
