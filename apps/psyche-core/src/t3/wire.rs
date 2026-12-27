// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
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
        if block["type"] != "text" {
            return None;
        }
        text.push_str(block["text"].as_str()?);
    }
    (!text.trim().is_empty()).then_some(text)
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
    ) -> io::Result<()> {
        let mut handle = json!({"sessionId":session});
        if let Some(answer) = recovered {
            handle["answer"] = json!(answer)
        }
        let result = match self.mode {
            Acp if resume => json!({}),
            Acp => handle,
            Mcp => {
                json!({"content":[{"type":"text","text":handle.to_string()}],"structuredContent":handle})
            }
        };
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
            Mcp => (
                "elicitation/create",
                json!({"message":format!("Session {session}. {title}"),
                "requestedSchema":{"type":"object","properties":{"allow":{"type":"boolean","title":"Confirm this action"}},"required":["allow"]}}),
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
            Mcp => result["action"] == "accept" && result["content"]["allow"] == true,
        }
    }
}
