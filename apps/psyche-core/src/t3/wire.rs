// SPDX-License-Identifier: AGPL-3.0-only
//! The only JSON-RPC projections of a session. Never serialize a journal or a raw error.
use crate::cli::T3Protocol::{self, Acp, Mcp};
use crate::protocol::{Event, QuestionReason};
use serde_json::{Value, json};
use std::io::{self, Write};

pub(super) struct Wire<'a> {
    pub mode: T3Protocol,
    pub out: &'a mut dyn Write,
    pub elicit: bool,
}

pub(super) fn field<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params[key].as_str().filter(|s| !s.trim().is_empty())
}

pub(super) fn prompt(p: &Value) -> Option<String> {
    let blocks = p["prompt"].as_array()?;
    let mut text = String::new();
    for block in blocks {
        match block["type"].as_str()? {
            "text" => text.push_str(block["text"].as_str()?),
            // A mention of a file. The agent reads it with its own tools.
            "resource_link" => text.push_str(&mention(block)?),
            "resource" => {
                let held = &block["resource"];
                text.push_str(&mention(held)?);
                if let Some(words) = held["text"].as_str() {
                    text.push_str(&format!("\n\n{words}\n\n"));
                }
            }
            _ => return None,
        }
    }
    (!text.trim().is_empty()).then_some(text)
}

/// A file as a Markdown link, with a local one under its plain path.
fn mention(file: &Value) -> Option<String> {
    let uri = field(file, "uri")?;
    let path = uri
        .strip_prefix("file://")
        .map(|path| path.strip_prefix("localhost").unwrap_or(path))
        .and_then(decoded);
    let place = path.as_deref().unwrap_or(uri);
    let last = || place.rsplit('/').find(|part| !part.is_empty());
    let name = field(file, "name").or_else(last).unwrap_or(place);
    let name = name.replace(['[', ']', '\r', '\n'], " ");
    let open = place.contains(|c: char| c.is_whitespace() || matches!(c, '(' | ')'));
    Some(match open {
        true => format!("[{name}](<{place}>)"),
        false => format!("[{name}]({place})"),
    })
}

/// The text behind the percent signs of a URI.
fn decoded(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first == b'%'
            && let [high, low, tail @ ..] = tail
            && let (Some(high), Some(low)) =
                ((*high as char).to_digit(16), (*low as char).to_digit(16))
        {
            bytes.push((high * 16 + low) as u8);
            rest = tail;
        } else {
            bytes.push(*first);
        }
    }
    String::from_utf8(bytes).ok()
}

pub(super) fn tools() -> Value {
    let session = json!({"type":"string","description":"ID returned by psyche_open"});
    json!({"tools":[
        {"name":"psyche_open","description":"Start a Psyche session or reopen a saved session in this workspace.",
         "inputSchema":{"type":"object","properties":{"sessionId":session},"additionalProperties":false}},
        {"name":"psyche_prompt","description":"Send one turn to an open Psyche session.",
         "inputSchema":{"type":"object","properties":{"sessionId":session,"text":{"type":"string"}},"required":["sessionId","text"],"additionalProperties":false}}
    ]})
}

impl Wire<'_> {
    fn send(&mut self, packet: Value) -> io::Result<()> {
        writeln!(self.out, "{packet}")?;
        self.out.flush()
    }

    pub fn reply(&mut self, id: &Value, result: Value) -> io::Result<()> {
        self.send(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    pub fn error(&mut self, id: &Value, code: i32, message: &str) -> io::Result<()> {
        self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
    }

    pub fn initialize(&mut self, id: &Value, p: &Value) -> io::Result<()> {
        let info = json!({"name":"psyche","version":env!("CARGO_PKG_VERSION")});
        let result = match self.mode {
            Acp => {
                json!({"protocolVersion":1,"agentCapabilities":{"loadSession":true},"agentInfo":info})
            }
            Mcp => {
                self.elicit = p["capabilities"]["elicitation"].is_object();
                json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":info})
            }
        };
        self.reply(id, result)
    }

    pub fn opened(
        &mut self,
        id: &Value,
        session: &str,
        resume: bool,
        recovered: Option<&str>,
        notice: Option<&str>,
        unconnected: &[String],
    ) -> io::Result<()> {
        let mut handle = json!({"sessionId":session});
        if let Some(notice) = notice {
            handle["notice"] = json!(notice)
        }
        if let Some(answer) = recovered {
            handle["answer"] = json!(answer)
        }
        let mut result = match self.mode {
            Acp if resume => json!({}),
            Acp => handle,
            Mcp => {
                json!({"content":[{"type":"text","text":handle.to_string()}],"structuredContent":handle})
            }
        };
        if !unconnected.is_empty() {
            result["_meta"] = json!({"psyche/unconnectedMcpServers":unconnected});
        }
        self.reply(id, result)
    }

    pub fn text(&mut self, session: &str, text: &str, user: bool) -> io::Result<()> {
        let kind = if user {
            "user_message_chunk"
        } else {
            "agent_message_chunk"
        };
        self.send(json!({"jsonrpc":"2.0","method":"session/update","params":{
            "sessionId":session,"update":{"sessionUpdate":kind,"content":{"type":"text","text":text}}
        }}))
    }

    pub fn progress(&mut self, token: &Value, index: u64, text: &str) -> io::Result<()> {
        self.send(json!({"jsonrpc":"2.0","method":"notifications/progress",
            "params":{"progressToken":token,"progress":index,"message":text}}))
    }

    pub fn answer(&mut self, id: &Value, text: &str, withdrawal: Option<Value>) -> io::Result<()> {
        let mut result = match self.mode {
            Acp => json!({"stopReason":"end_turn"}),
            Mcp => json!({"content":[{"type":"text","text":text}]}),
        };
        if let Some(details) = withdrawal {
            result["_meta"] = json!({"psyche/withdrawal":details});
        }
        self.reply(id, result)
    }

    pub fn immediate_reply(
        &mut self,
        id: &Value,
        session: &str,
        progress: &Value,
        events: &[Event],
    ) -> io::Result<()> {
        // Include only message numbers and Core's public receipt, never source text.
        let (notice, events) = match events {
            [Event::PrivacyNotice { scope, .. }, rest @ ..] => (format!("{scope} "), rest),
            _ => (String::new(), events),
        };
        let (text, details) = match events {
            [
                Event::ForgetQuestion {
                    matches, proposed, ..
                },
            ] => {
                let text = match proposed {
                    Some(seq) => format!(
                        "Matching messages {matches:?}. Forget only message {seq} in full, including attachments? Reply yes or no, or send 'Forget message N' with a matching number."
                    ),
                    None => "Nothing was removed. Specify a topic or send 'Forget message N' with a message number.".to_owned(),
                };
                (
                    text,
                    json!({"type":"forget_question","matches":matches,"proposed":proposed}),
                )
            }
            [Event::ForgetCancelled { .. }] => (
                "Cancelled. Nothing was removed.".to_owned(),
                json!({"type":"forget_cancelled"}),
            ),
            [Event::Forgotten { seq, scope, .. }] => (
                format!("Forgot message {seq}. {scope}"),
                json!({"type":"forgotten","seq":seq,"scope":scope}),
            ),
            [Event::Error { code, .. }] if code == "withdrawal_unconfirmed" => {
                return self.error(
                    id,
                    -32000,
                    "Withdrawal unconfirmed. Check session history before retrying.",
                );
            }
            // Core wrote this cause, and it can ask the person to rephrase.
            [Event::Error { code, cause, .. }] if code == "invalid" => {
                return self.error(id, -32000, cause);
            }
            _ => return self.error(id, -32000, "Turn was not started"),
        };
        let text = notice + &text;
        match self.mode {
            Acp => self.text(session, &text, false)?,
            Mcp if !progress.is_null() => self.progress(progress, 1, &text)?,
            Mcp => {}
        }
        self.answer(id, &text, Some(details))
    }

    pub fn ask(&mut self, session: &str, id: &str, event: &Event) -> io::Result<()> {
        let Event::Permission {
            tool,
            arguments,
            reason,
            run,
            act,
            revision,
            permission,
            ..
        } = event
        else {
            unreachable!()
        };
        let action = match reason {
            QuestionReason::Permission => "Allow once?",
            QuestionReason::Unknown => "Outcome unknown. Review a possible duplicate retry?",
            QuestionReason::RetryPermission => {
                "Allow retry once? This may repeat an earlier action."
            }
        };
        let title = format!("{action} {tool} {arguments}");
        let (method, params) = match self.mode {
            Acp => (
                "session/request_permission",
                json!({"sessionId":session,
                "toolCall":{"toolCallId":id,"title":title,"status":"pending","rawInput":serde_json::from_str::<Value>(arguments).ok()},
                "options":[{"optionId":"allow","name":"Yes","kind":"allow_once"},{"optionId":"deny","name":"No","kind":"reject_once"}]}),
            ),
            // Clients with one button for consent, such as T3 Code, fill in a
            // choice named "allow". They cancel a form with a yes-or-no field.
            Mcp => (
                "elicitation/create",
                json!({"message":format!("Session {session}. {title}"),
                "requestedSchema":{"type":"object","properties":{"decision":{"type":"string","title":"Decision","enum":["allow","deny"],"enumNames":["Allow once","Deny"]}},"required":["decision"]}}),
            ),
        };
        let mut params = params;
        params["_meta"] = json!({"psyche/run":run,"psyche/act":act,"psyche/revision":revision,"psyche/permission":permission});
        self.send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
    }

    pub fn approved(&self, packet: &Value) -> bool {
        if packet.get("error").is_some() {
            return false;
        }
        let result = &packet["result"];
        match self.mode {
            Acp => {
                result["outcome"]["outcome"] == "selected"
                    && result["outcome"]["optionId"] == "allow"
            }
            Mcp => result["action"] == "accept" && result["content"]["decision"] == "allow",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mentioned_file_arrives_as_a_link_in_the_words_around_it() {
        let words = |blocks: Value| prompt(&json!({"prompt": blocks}));
        let text = |text: &str| json!({"type":"text","text":text});
        let link = |uri: &str, name: &str| json!({"type":"resource_link","uri":uri,"name":name});
        for (blocks, expected) in [
            (
                json!([
                    text("Read "),
                    link("file:///work/notes.txt", "notes.txt"),
                    text(" first.")
                ]),
                "Read [notes.txt](/work/notes.txt) first.",
            ),
            (
                json!([link("file:///work/%EC%9E%90%EB%91%90%20%281%29.md", "plum")]),
                "[plum](</work/\u{c790}\u{b450} (1).md>)",
            ),
            (
                json!([link("https://example.com/a", " ")]),
                "[a](https://example.com/a)",
            ),
            (
                json!([{"type":"resource","resource":{"uri":"file:///a.txt","text":"pears"}}]),
                "[a.txt](/a.txt)\n\npears\n\n",
            ),
            // Only the contents cannot be read here.
            (
                json!([{"type":"resource","resource":{"uri":"file:///a.bin","blob":"AA=="}}]),
                "[a.bin](/a.bin)",
            ),
        ] {
            assert_eq!(words(blocks.clone()).as_deref(), Some(expected), "{blocks}");
        }
        for blocks in [
            json!([]),
            json!([text(" ")]),
            json!([text("Look"), {"type":"image","data":"AA==","mimeType":"image/png"}]),
            json!([{"type":"resource_link","name":"notes.txt"}]),
        ] {
            assert_eq!(words(blocks.clone()), None, "{blocks}");
        }
    }

    #[test]
    fn uncertain_withdrawal_is_an_error_without_the_underlying_cause() {
        for mode in [Acp, Mcp] {
            let mut bytes = Vec::new();
            let mut wire = Wire {
                mode,
                out: &mut bytes,
                elicit: false,
            };
            let error = Event::Error {
                id: Some(1),
                run: None,
                code: "withdrawal_unconfirmed".into(),
                cause: "private detail".into(),
            };
            wire.immediate_reply(&json!(7), "session", &json!(7), &[error])
                .unwrap();
            let reply: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(reply["id"], 7);
            assert!(
                reply["error"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("unconfirmed")
            );
            assert!(!reply.to_string().contains("private detail"));
        }
    }
}
