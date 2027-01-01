// SPDX-License-Identifier: AGPL-3.0-only
//! An app in a few lines that answers as the Swift library does, with one form.
use psys_surface_desktop::Desktop;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, duplex, split},
    sync::{Mutex, mpsc},
};

#[derive(Default)]
pub struct Form {
    pub city: String,
    pub size: String,
    pub account: String,
    pub secret: String,
    pub status: String,
    pub dialog: bool,
    /// Every act that arrived.
    pub acts: Vec<Value>,
    pub person: u64,
    pub picture: Option<PathBuf>,
    /// Parts of the screen that do not answer.
    pub unread: Vec<String>,
    /// Work on the next act until the other side stops it.
    pub slow: bool,
    /// The acts that were stopped.
    pub stops: Vec<Value>,
    /// Take the next act and never answer it.
    pub silent: bool,
}

pub struct App {
    pub form: Arc<Mutex<Form>>,
    say: mpsc::UnboundedSender<Value>,
}

impl App {
    /// The person moves the pointer.
    pub async fn person(&self) {
        let mut form = self.form.lock().await;
        form.person += 1;
        let news = json!({"event": "person", "count": form.person});
        self.say.send(news).unwrap();
    }
}

pub fn start(version: u64) -> (App, DuplexStream) {
    let (ours, theirs) = duplex(1 << 16);
    let (from, mut to) = split(theirs);
    let form = Arc::new(Mutex::new(Form {
        city: "Seoul".into(),
        size: "Small".into(),
        status: "Nothing yet".into(),
        ..Form::default()
    }));
    let (say, mut said) = mpsc::unbounded_channel::<Value>();
    tokio::spawn(async move {
        while let Some(line) = said.recv().await {
            let line = format!("{line}\n");
            if to.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
    });
    let app = App {
        form: form.clone(),
        say: say.clone(),
    };
    tokio::spawn(async move {
        let mut lines = BufReader::new(from).lines();
        let mut under_way = None;
        while let Ok(Some(line)) = lines.next_line().await {
            let request: Value = serde_json::from_str(&line).unwrap();
            let id = &request["id"];
            let mut form = form.lock().await;
            if form.slow && request["ask"] == "act" {
                under_way = Some(id.clone());
                continue;
            }
            if request["ask"] == "stop" {
                form.stops.push(request["of"].clone());
                if let Some(act) = under_way.take_if(|act| *act == request["of"]) {
                    let error = json!({"kind": "yielded", "begun": true});
                    say.send(json!({"id": act, "error": error})).unwrap();
                }
            }
            match form.answer(&request, version) {
                Some(Ok(ok)) => say.send(json!({"id": id, "ok": ok})).unwrap(),
                Some(Err(error)) => say.send(json!({"id": id, "error": error})).unwrap(),
                // Hang up with the request in hand.
                None => return,
            }
        }
    });
    (app, ours)
}

pub async fn open() -> (App, Desktop) {
    let (app, stream) = start(1);
    let (from, to) = split(stream);
    let desktop = tokio::time::timeout(Duration::from_secs(5), Desktop::over(from, to));
    (app, desktop.await.unwrap().unwrap())
}

impl Form {
    fn answer(&mut self, request: &Value, version: u64) -> Option<Result<Value, Value>> {
        let permissions = json!({"accessibility": true, "capture": true, "person": true});
        Some(match request["ask"].as_str().unwrap() {
            "hello" => Ok(json!({"version": version, "permissions": permissions})),
            "windows" => Ok(
                json!([{"id": 1, "app": "", "app_name": "TestForm", "pid": 7, "title": "Order",
                "focused": true, "minimized": false}]),
            ),
            "look" if request["window"] == 9 => Err(json!({"kind": "closed"})),
            "look" => Ok(self.look(request["picture"] == true)),
            "credential" if request["place"] == "dev.psyche.test" => {
                Ok(json!({"account": "mara", "secret": "open sesame"}))
            }
            "credential" => Ok(Value::Null),
            "act" | "focus" if self.silent => return None,
            "act" | "focus" if request["person"] != self.person => {
                Err(json!({"kind": "yielded", "begun": false}))
            }
            "act" => self.act(&request["act"]),
            "focus" => Ok(json!({"dialog": null})),
            "stop" => Ok(json!(true)),
            _ => Err(json!({"kind": "unsupported", "message": "this request"})),
        })
    }

    fn look(&self, picture: bool) -> Value {
        let field = |id: u32, name: &str, value: &str| json!({"id": format!("r.1.{id}"), "depth": 1, "role": "AXTextField", "description": name, "value": value});
        let button = |id: u32, title: &str| json!({"id": format!("r.1.{id}"), "depth": 1, "role": "AXButton", "title": title});
        let mut secret = field(6, "Password", &"•".repeat(self.secret.len()));
        secret["subrole"] = "AXSecureTextField".into();
        json!({
            "title": "Order", "scrolled": 490, "unread": self.unread, "view": {"width": 480.0, "height": 560.0},
            "dialog": self.dialog.then(|| json!({"kind": "sheet", "message": "Really cancel?"})),
            "picture": self.picture.as_ref().filter(|_| picture),
            "elements": [
                {"id": "r.1.1", "depth": 0, "role": "AXWindow", "title": "Order"},
                {"id": "r.1.2", "depth": 1, "role": "AXStaticText", "value": self.status},
                field(3, "City", &self.city),
                {"id": "r.1.4", "depth": 1, "role": "AXPopUpButton", "description": "Size", "value": self.size},
                button(8, "Send"),
                button(9, "Cancel order"),
                field(5, "Account", &self.account),
                secret,
                button(7, "Sign in"),
            ],
        })
    }

    fn act(&mut self, act: &Value) -> Result<Value, Value> {
        self.acts.push(act.clone());
        let text = || act["text"].as_str().unwrap().to_owned();
        match (
            act["act"].as_str().unwrap(),
            &act["into"],
            &act["at"]["element"],
        ) {
            ("type", into, _) => match into.as_str() {
                Some("r.1.3") => self.city = text(),
                Some("r.1.5") => self.account = text(),
                Some("r.1.6") => self.secret = text(),
                _ => return Err(json!({"kind": "gone"})),
            },
            ("click", _, at) => match at.as_str() {
                Some("r.1.8") => self.status = format!("Sent {}, {}", self.city, self.size),
                Some("r.1.9") => self.dialog = true,
                Some("r.1.7") if self.secret == "open sesame" => {
                    self.status = format!("Hello {}", self.account);
                }
                Some("r.1.7") => self.status = "Wrong password".into(),
                _ => return Err(json!({"kind": "gone"})),
            },
            ("choose", ..) if act["from"] != "r.1.4" => return Err(json!({"kind": "gone"})),
            ("choose", ..) if act["option"] == "Large" => self.size = "Large".into(),
            ("choose", ..) => {
                let why = "no such option. There are: Small, Large";
                return Err(json!({"kind": "refused", "message": why}));
            }
            ("answer", ..) if !self.dialog => {
                return Err(json!({"kind": "refused", "message": "no dialog is open"}));
            }
            ("answer", ..) => {
                self.dialog = false;
                self.status = if act["accept"] == true {
                    "Cancelled"
                } else {
                    "Kept"
                }
                .into();
            }
            _ => return Err(json!({"kind": "unsupported", "message": "this act"})),
        }
        let dialog = self
            .dialog
            .then(|| json!({"kind": "sheet", "message": "Really cancel?"}));
        Ok(json!({"dialog": dialog}))
    }
}
