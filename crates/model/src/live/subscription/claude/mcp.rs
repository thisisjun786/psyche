// SPDX-License-Identifier: AGPL-3.0-only
//! Psyche's tools as an MCP server on the client's own pipes. The server
//! describes tools and passes calls on. It has no way to run one.
use crate::live::subscription::turn::{Answered, Tool};
use psyche_types::ModelError;
use serde::Serialize;
use serde_json::{Value, json, value::RawValue};

const SERVER: &str = "psyche";
/// What the client puts before each tool name the model sees.
const PREFIX: &str = "mcp__psyche__";
/// A rule that covers the whole server.
pub(super) const ALLOWED: &str = "mcp__psyche";
pub(super) const CONFIG: &str = r#"{"mcpServers":{"psyche":{"type":"sdk","name":"psyche"}}}"#;
pub(super) const HELLO: &str = r#"{"type":"control_request","request_id":"psyche-start","request":{"subtype":"initialize","hooks":null,"sdkMcpServers":["psyche"]}}"#;

/// The API's limit for a tool name, prefix included.
const MAX_NAME: usize = 64;
/// The client moves a longer result into a file the model cannot open. It
/// honors this much. Longer results reach the model through the transcript.
const MAX_RESULT_CHARS: usize = 500_000;
pub(super) const MAX_RESULTS: usize = 400_000;

struct Name {
    local: String,
    seen: String,
}

/// The tools of one request.
pub(super) struct Declared {
    names: Vec<Name>,
    list: Box<RawValue>,
}

/// A tool request the client is waiting on.
pub(super) struct Request {
    control: Value,
    rpc: Value,
    /// The model's ID for the call.
    pub call: String,
}

pub(super) enum Reply {
    Now(String),
    Call(Request),
    /// The client no longer says which call it wants to run.
    Unsupported,
}

pub(super) fn seen(name: &str) -> String {
    format!("{PREFIX}{name}")
}

fn success(control: &Value, response: Value) -> String {
    json!({"type":"control_response","response":{
        "subtype":"success","request_id":control,"response":response}})
    .to_string()
}

fn rpc(control: &Value, id: &Value, result: Value) -> String {
    success(
        control,
        json!({"mcp_response":{"jsonrpc":"2.0","id":id,"result":result}}),
    )
}

pub(super) fn result(answered: &Answered) -> Value {
    json!({"content":[{"type":"text","text":answered.text}],"isError":answered.error})
}

impl Request {
    pub fn answer(&self, result: &Value) -> String {
        rpc(&self.control, &self.rpc, result.clone())
    }
}

impl Declared {
    pub fn new(tools: &[Tool]) -> Result<Self, ModelError> {
        #[derive(Serialize)]
        struct Shown<'a> {
            name: &'a str,
            description: &'a str,
            #[serde(rename = "inputSchema")]
            schema: &'a RawValue,
            #[serde(rename = "_meta")]
            meta: Value,
        }
        let invalid = || ModelError::Refused("Invalid model input".into());
        let names: Vec<_> = tools
            .iter()
            .map(|tool| Name {
                local: tool.name.clone(),
                seen: seen(&tool.name),
            })
            .collect();
        if names.iter().any(|name| name.seen.len() > MAX_NAME) {
            return Err(invalid());
        }
        let shown: Vec<_> = tools
            .iter()
            .map(|tool| Shown {
                name: &tool.name,
                description: &tool.description,
                schema: tool.input_schema,
                meta: json!({"anthropic/maxResultSizeChars":MAX_RESULT_CHARS}),
            })
            .collect();
        let list = serde_json::value::to_raw_value(&shown).map_err(|_| invalid())?;
        Ok(Self { names, list })
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// Psyche's name for a tool, if this request declared it.
    pub fn local(&self, seen: &str) -> Option<&str> {
        let found = self.names.iter().find(|name| name.seen == seen)?;
        Some(&found.local)
    }

    pub fn request(&self, event: &Value) -> Reply {
        let control = &event["request_id"];
        let request = &event["request"];
        if request["subtype"] == "can_use_tool" {
            return Reply::Now(success(
                control,
                json!({"behavior":"deny","message":"Psyche decides which tools run."}),
            ));
        }
        if request["subtype"] != "mcp_message" || request["server_name"] != SERVER {
            return Reply::Now(
                json!({"type":"control_response","response":{
                    "subtype":"error","request_id":control,"error":"unsupported request"}})
                .to_string(),
            );
        }
        let message = &request["message"];
        let id = &message["id"];
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion":params["protocolVersion"],
                "capabilities":{"tools":{}},
                "serverInfo":{"name":SERVER,"version":env!("CARGO_PKG_VERSION")}}),
            "tools/list" => return Reply::Now(self.listed(control, id)),
            "tools/call" => {
                let Some(call) = params["_meta"]["claudecode/toolUseId"].as_str() else {
                    return Reply::Unsupported;
                };
                return Reply::Call(Request {
                    control: control.clone(),
                    rpc: id.clone(),
                    call: call.into(),
                });
            }
            // Notifications carry no ID and `ping` expects an empty result.
            method if method == "ping" || method.starts_with("notifications/") => json!({}),
            _ => {
                return Reply::Now(success(
                    control,
                    json!({"mcp_response":{"jsonrpc":"2.0","id":id,
                        "error":{"code":-32601,"message":"Method not found"}}}),
                ));
            }
        };
        Reply::Now(rpc(control, id, result))
    }

    // Splice the list in as text. Parsing it would reorder each schema.
    fn listed(&self, control: &Value, id: &Value) -> String {
        format!(
            r#"{{"type":"control_response","response":{{"subtype":"success","request_id":{control},"response":{{"mcp_response":{{"jsonrpc":"2.0","id":{id},"result":{{"tools":{}}}}}}}}}}}"#,
            self.list
        )
    }
}
