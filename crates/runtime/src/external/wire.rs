// SPDX-License-Identifier: AGPL-3.0-only
use psys_outlets::worker::{Artifact, Progress, Protocol};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read};
use tokio::sync::mpsc;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    task: String,
    pub outputs: Vec<String>,
}

impl Request {
    pub fn encode(&self, protocol: Protocol, id: &str) -> Option<Vec<u8>> {
        if self.task.trim().is_empty() || !crate::children::worker::valid_outputs(&self.outputs) {
            return None;
        }
        let mut params = json!({"task":self.task,"outputs":self.outputs});
        match protocol {
            Protocol::JsonLines => params["id"] = json!(id),
            Protocol::JsonRpc => {
                params = json!({
                    "jsonrpc":"2.0", "method":"session/prompt", "id":id, "params":params
                })
            }
        }
        let mut bytes = params.to_string().into_bytes();
        bytes.push(b'\n');
        // One atomic write to the empty Linux control pipe at release.
        (bytes.len() <= super::MAX_FRAME).then_some(bytes)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    path: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Line {
    Progress { id: String, percent: u8 },
    Result { id: String, artifacts: Vec<File> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultBody {
    artifacts: Vec<File>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Rpc {
    Update {
        jsonrpc: String,
        method: String,
        params: Line,
    },
    Result {
        jsonrpc: String,
        id: String,
        result: ResultBody,
    },
}

fn decode(protocol: Protocol, bytes: &[u8]) -> Option<Line> {
    match protocol {
        Protocol::JsonLines => serde_json::from_slice(bytes).ok(),
        Protocol::JsonRpc => match serde_json::from_slice(bytes).ok()? {
            Rpc::Update {
                jsonrpc,
                method,
                params: line @ Line::Progress { .. },
            } if jsonrpc == "2.0" && method == "session/update" => Some(line),
            Rpc::Result {
                jsonrpc,
                id,
                result,
            } if jsonrpc == "2.0" => Some(Line::Result {
                id,
                artifacts: result.artifacts,
            }),
            _ => None,
        },
    }
}

// Bound the whole conversation, including unterminated lines. Require EOF
// after exactly one receipt. Progress cannot block cancellation or convey text.
pub(super) fn collect(
    stream: impl Read,
    most: u64,
    protocol: Protocol,
    mut event: Progress,
    send: &mpsc::Sender<Progress>,
) -> Option<Vec<Artifact>> {
    let mut input = BufReader::new(stream.take(most));
    let mut bytes = Vec::new();
    let mut receipt = None;
    loop {
        bytes.clear();
        if input.read_until(b'\n', &mut bytes).ok()? == 0 {
            return (input.get_ref().limit() > 0).then_some(receipt).flatten();
        }
        if receipt.is_some() || bytes.last() != Some(&b'\n') {
            return None;
        }
        match decode(protocol, &bytes)? {
            Line::Progress { id, percent } if id == event.id && percent <= 100 => {
                event.percent = percent;
                let _ = send.try_send(event.clone());
            }
            Line::Result { id, artifacts } if id == event.id => {
                receipt = Some(
                    artifacts
                        .into_iter()
                        .map(|f| Artifact {
                            path: f.path,
                            text: f.text,
                        })
                        .collect(),
                );
            }
            _ => return None,
        }
    }
}

pub(super) fn receipt(id: &str, artifacts: Vec<Artifact>) -> String {
    let files: Vec<Value> = artifacts
        .into_iter()
        .map(|f| json!({"path":f.path,"text":f.text}))
        .collect();
    json!({"id":id,"artifacts":files}).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_cannot_supply_paths_or_environment_options() {
        for outputs in [
            vec![],
            vec![""],
            vec!["."],
            vec![".."],
            vec!["../outside"],
            vec!["/file"],
            vec!["nested/name"],
            vec!["out", "out"],
        ] {
            let request: Request =
                serde_json::from_value(json!({"task":"write","outputs":outputs})).unwrap();
            assert!(request.encode(Protocol::JsonLines, "id").is_none());
        }
        assert!(
            serde_json::from_value::<Request>(
                json!({"task":"write","outputs":["file"],"env":{"A":"B"}})
            )
            .is_err()
        );
    }

    #[test]
    fn a_worker_cannot_mix_dialects_or_issue_permissions() {
        for bytes in [
            br#"{"id":"a","percent":1,"allow":true}"#.as_slice(),
            br#"{"id":"a","id":"b","artifacts":[]}"#,
            br#"{"id":"a","artifacts":[],"percent":50}"#,
            br#"{"jsonrpc":"2.0","id":"a","result":{"artifacts":[]}}"#,
        ] {
            assert!(decode(Protocol::JsonLines, bytes).is_none());
        }
        assert!(decode(Protocol::JsonRpc,br#"{"jsonrpc":"2.0","method":"session/update","params":{"id":"a","artifacts":[]}}"#).is_none());
    }
}
