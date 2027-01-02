// SPDX-License-Identifier: AGPL-3.0-only
//! A light browser with one scripted page. It knows a part of the protocol, as
//! small DevTools browsers do: no accessibility tree and no world beside the page.
use futures_util::{SinkExt, StreamExt};
use psys_surface::Hands;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    net::SocketAddr,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tokio_tungstenite::{accept_async, client_async, tungstenite::Message};

/// A frame in the page, and how much of it the browser gives.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Inner {
    /// Its elements are there, and nothing runs in its document.
    Refused,
    /// It runs in a process of its own, so the page's tree of frames leaves it out.
    Elsewhere,
    /// The same, and nobody sees it.
    Hidden,
}

#[derive(Default)]
pub struct State {
    tab: String,
    address: String,
    loads: u32,
    sessions: u32,
    city: String,
    all: bool,
    said: String,
    cookies: Vec<Value>,
    /// Handles on elements that nobody has released.
    pub handles: u32,
    /// Commands that it heard, in their order.
    pub heard: Vec<String>,
    /// Take this command and end the connection without an answer.
    pub die_at: Option<&'static str>,
    /// The person starts to type while this command is answered.
    pub person_at: Option<(&'static str, Hands)>,
    pub inner: Option<Inner>,
    /// How far the page is scrolled at each look, as it glides to the last one.
    pub tops: VecDeque<u32>,
    /// The tab is gone and its ID can be used again before the answer arrives.
    pub closing: Option<(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    )>,
}

/// A look at the place of the page that fails.
pub const UNSEEN: u32 = u32::MAX;

pub type Light = Arc<Mutex<State>>;

pub async fn serve() -> (SocketAddr, Light) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let light = Light::default();
    light.lock().unwrap().tab = address.to_string();
    let state = light.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream, address, state.clone()));
        }
    });
    (address, light)
}

async fn answer(mut stream: TcpStream, address: SocketAddr, state: Light) {
    let mut start = [0; 32];
    let read = stream.peek(&mut start).await.unwrap_or_default();
    if start[..read].starts_with(b"GET /json/version ") {
        // Close with nothing unread, or the answer may be lost.
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            match stream.read_u8().await {
                Ok(byte) => request.push(byte),
                Err(_) => return,
            }
        }
        let body = json!({"webSocketDebuggerUrl": format!("ws://{address}/session")}).to_string();
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        stream.write_all((head + &body).as_bytes()).await.ok();
        return;
    }
    let Ok(mut socket) = accept_async(stream).await else {
        return;
    };
    while let Some(Ok(message)) = socket.next().await {
        let Ok(command) = serde_json::from_slice::<Value>(&message.into_data()) else {
            return;
        };
        let method = command["method"].as_str().unwrap();
        let reply = {
            let mut state = state.lock().unwrap();
            state.heard.push(method.into());
            if state.die_at == Some(method) {
                return;
            }
            if let Some((at, hands)) = &state.person_at
                && *at == method
            {
                hands.person();
            }
            state.reply(method, &command["params"])
        };
        if method == "Target.closeTarget" {
            let closing = state.lock().unwrap().closing.take();
            if let Some((gone, resume)) = closing {
                gone.send(()).unwrap();
                resume.await.unwrap();
            }
        }
        let mut reply = match reply {
            Some(result) => json!({"result": result}),
            None => json!({"error": {"code": -32601, "message": "no such method"}}),
        };
        reply["id"] = command["id"].clone();
        reply["sessionId"] = command["sessionId"].clone();
        if socket.send(Message::text(reply.to_string())).await.is_err() {
            return;
        }
    }
}

/// Stands before a real browser and does not know these methods.
pub async fn without(browser: SocketAddr, path: &str, hidden: &'static [&'static str]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let endpoint = format!("ws://{browser}{path}");
    tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut caller = accept_async(stream).await.unwrap();
        let stream = TcpStream::connect(browser).await.unwrap();
        let (mut browser, _) = client_async(endpoint, stream).await.unwrap();
        loop {
            tokio::select! {
                Some(Ok(message)) = caller.next() => {
                    let command: Value = serde_json::from_slice(&message.clone().into_data()).unwrap_or_default();
                    if hidden.iter().any(|method| command["method"] == *method) {
                        let reply = json!({"id": command["id"], "sessionId": command["sessionId"],
                            "error": {"code": -32601, "message": "no such method"}});
                        caller.send(Message::text(reply.to_string())).await.unwrap();
                    } else {
                        browser.send(message).await.unwrap();
                    }
                }
                Some(Ok(message)) = browser.next() => caller.send(message).await.unwrap(),
                else => return,
            }
        }
    });
    format!("ws://{address}/")
}

impl State {
    fn reply(&mut self, method: &str, params: &Value) -> Option<Value> {
        let value = |value: Value| Some(json!({"result": {"value": value}}));
        match method {
            "Target.createTarget" => Some(json!({"targetId": self.tab})),
            "Target.closeTarget" => Some(json!({"success": true})),
            "Target.attachToTarget" => {
                self.sessions += 1;
                Some(json!({"sessionId": format!("S{}", self.sessions)}))
            }
            "Page.getFrameTree" => {
                let loader = format!("LID-{:010}", self.loads);
                let mut tree = json!({"frame": {"id": "F", "loaderId": loader}});
                if self.inner == Some(Inner::Refused) {
                    tree["childFrames"] = json!([{"frame":
                        {"id": "G", "loaderId": "LID-inner", "url": "http://light/inner"}}]);
                }
                Some(json!({"frameTree": tree}))
            }
            "Page.navigate" => {
                *self = Self {
                    address: params["url"].as_str()?.into(),
                    loads: self.loads + 1,
                    sessions: self.sessions,
                    city: "Seoul".into(),
                    said: "Nothing yet".into(),
                    cookies: std::mem::take(&mut self.cookies),
                    heard: std::mem::take(&mut self.heard),
                    person_at: self.person_at.take(),
                    ..Self::default()
                };
                Some(json!({"frameId": "F"}))
            }
            // How far it is scrolled. The last place stays.
            "Runtime.evaluate"
                if params["expression"]
                    .as_str()
                    .is_some_and(|script| script.contains("elementFromPoint")) =>
            {
                let top = match self.tops.len() {
                    0 | 1 => self.tops.front().copied(),
                    _ => self.tops.pop_front(),
                };
                match top {
                    Some(UNSEEN) => Some(json!({"exceptionDetails": {"text": "busy"}})),
                    top => value(json!([0, top.unwrap_or_default()])),
                }
            }
            "Runtime.evaluate" => value(json!({
                "address": self.address, "title": "Order", "state": "complete", "drawn": 0,
                "text": format!("Order\n{}", self.said), "markup": null, "view": null,
            })),
            "DOM.getDocument" => {
                let text = |text: &str| json!([{"nodeName": "#text", "nodeValue": text}]);
                let mut root = json!({"nodeName": "#document", "children": [
                    {"nodeName": "H1", "backendNodeId": 4, "children": text("Order")},
                    {"nodeName": "INPUT", "backendNodeId": 5, "attributes": ["placeholder", "City", "value", "Seoul"]},
                    {"nodeName": "BUTTON", "backendNodeId": 6, "children": text("Send")},
                ]});
                if let Some(inner) = self.inner {
                    let mut frame = holder();
                    if inner == Inner::Refused {
                        frame["contentDocument"] = json!({"nodeName": "#document", "children": [
                            {"nodeName": "BUTTON", "backendNodeId": 8, "children": text("Inner")},
                        ]});
                    }
                    root["children"].as_array_mut()?.push(frame);
                }
                Some(json!({"root": root}))
            }
            "DOM.getFrameOwner" => Some(json!({"backendNodeId": 7})),
            "DOM.describeNode" => Some(json!({"node": holder()})),
            "DOM.scrollIntoViewIfNeeded" => Some(json!({})),
            "DOM.getContentQuads" => {
                let top = params["backendNodeId"].as_i64()? * 20;
                let low = top + 20;
                Some(json!({"quads": [[0, top, 90, top, 90, low, 0, low]]}))
            }
            "Page.getLayoutMetrics" => Some(
                json!({"cssLayoutViewport": {"clientWidth": 800, "clientHeight": 600, "pageX": 0, "pageY": 0}}),
            ),
            "DOM.resolveNode" => {
                self.handles += 1;
                Some(json!({"object": {"objectId": params["backendNodeId"]}}))
            }
            "Runtime.releaseObjectGroup" => {
                self.handles = 0;
                Some(json!({}))
            }
            // A look asks about fields and an act about one.
            "Runtime.callFunctionOn" if params["arguments"][0]["objectId"] == 5 => {
                value(json!([{"value": self.city, "state": null}]))
            }
            "Runtime.callFunctionOn"
                if params["functionDeclaration"]
                    .as_str()?
                    .contains("checkVisibility") =>
            {
                value(json!(self.inner != Some(Inner::Hidden)))
            }
            "Runtime.callFunctionOn" => {
                self.all = params["arguments"][0]["value"] == true;
                value(json!(""))
            }
            "Input.insertText" => {
                if self.all {
                    self.city.clear();
                }
                self.city += params["text"].as_str()?;
                Some(json!({}))
            }
            "Input.dispatchMouseEvent" => {
                if params["type"] == "mouseReleased" && params["y"].as_f64()? > 120.0 {
                    self.said = format!("Sent {}", self.city);
                }
                Some(json!({}))
            }
            "Storage.getCookies" => Some(json!({"cookies": self.cookies})),
            "Storage.setCookies" => {
                self.cookies
                    .extend(params["cookies"].as_array()?.iter().cloned());
                Some(json!({}))
            }
            _ => None,
        }
    }
}

/// The element that holds the inner frame.
fn holder() -> Value {
    json!({"nodeName": "IFRAME", "backendNodeId": 7, "frameId": "G",
        "attributes": ["src", "http://light/inner"]})
}
