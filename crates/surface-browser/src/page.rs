// SPDX-License-Identifier: AGPL-3.0-only
//! Reads one tab. `operate` does the acts.
use crate::{
    browser::Link,
    read::{Frame, Tree, accessible, closed_parts, cut, documents, frames, outside, tagged},
    tabs::Shared,
    wire::{Condition, Fail, Reply, text},
};
use base64::{Engine, prelude::BASE64_STANDARD};
use psys_outlets::BoxFuture;
use psys_surface::{
    Act, Completeness, Done, Element, Error, Hands, Lease, Look, Missed, Picture, Shot, Surface,
    Until, View, Want,
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::watch, time::sleep};

/// Runs beside the page in a world of its own, so the page cannot change what it sees.
const READ: &str = r"(markup => {
  const shown = e => e.checkVisibility() || getComputedStyle(e).display === 'contents';
  const parts = [document.body ? document.body.innerText : document.documentElement?.textContent ?? ''];
  let drawn = 0, hasFrames = false;
  const walk = root => {
    for (const e of root.querySelectorAll('*')) {
      if (e.tagName === 'IFRAME' || e.tagName === 'FRAME') hasFrames = true;
      if (e.tagName === 'CANVAS' && shown(e)) drawn++;
      if (!e.shadowRoot || !shown(e)) continue;
      for (const c of e.shadowRoot.childNodes) {
        if (c.nodeType === 3) parts.push(c.data.trim());
        else if (c.nodeType === 1 && shown(c)) parts.push(c.innerText ?? '');
      }
      walk(e.shadowRoot);
    }
  };
  walk(document);
  const page = document.scrollingElement ?? document.documentElement;
  return {
    address: location.href, title: document.title, state: document.readyState, drawn, hasFrames,
    text: parts.filter(part => part).join('\n'),
    markup: markup ? document.documentElement?.outerHTML ?? '' : null,
    view: page && { width: innerWidth, height: innerHeight, left: scrollX, top: scrollY,
      page_width: page.scrollWidth, page_height: page.scrollHeight },
  };
})";

/// Whether an element that holds a frame can be seen in its own document.
const SHOWN: &str = "function() {
  return this.clientWidth > 0 && this.clientHeight > 0 &&
    this.checkVisibility({ visibilityProperty: true, checkVisibilityCSS: true });
}";

/// The name of that world. The browser makes it once for each document.
const WORLD: &str = "psyche";

/// The browser keeps a handle on each element that an act resolves, under this name.
pub const HANDLES: &str = "psyche";

/// Names the handles of one look, since looks run beside each other and beside an act.
static LOOKS: AtomicU64 = AtomicU64::new(0);

/// What these fields hold now. Their attributes only tell what they began with.
const LIVE: &str = r"function(...fields) {
  return fields.map(e => {
    if (e.tagName === 'OPTION') return { value: e.getAttribute('value'), state: e.selected ? 'selected' : null };
    if (e.tagName === 'SELECT') return { value: [...e.selectedOptions].map(o => o.label.trim()).join(', '), state: null };
    if (!/^(checkbox|radio)$/.test(e.type)) return { value: e.value, state: null };
    return { value: e.getAttribute('value'), state: e.indeterminate ? 'checked=mixed' : e.checked ? 'checked' : null };
  });
}";

/// Releases handles on elements, also when nobody waits for the work any longer.
/// The browser would keep those elements until the page is left.
pub struct Handles<'a> {
    page: &'a Page,
    group: String,
}

impl<'a> Handles<'a> {
    pub(crate) fn new(page: &'a Page, group: impl Into<String>) -> Self {
        let group = group.into();
        Self { page, group }
    }

    fn look(page: &'a Page) -> Self {
        let look = LOOKS.fetch_add(1, Ordering::Relaxed);
        Self::new(page, format!("{HANDLES}-look-{look}"))
    }
}

impl Drop for Handles<'_> {
    fn drop(&mut self) {
        let params = json!({"objectGroup": self.group});
        self.page.tell("Runtime.releaseObjectGroup", params);
    }
}

/// One tab of a browser.
pub struct Page {
    pub(crate) link: Arc<Link>,
    pub(crate) shared: Shared,
    pub(crate) condition: watch::Receiver<Condition>,
    session: String,
    tab: String,
}

impl Drop for Page {
    fn drop(&mut self) {
        self.link.wire.detach(&self.session);
    }
}

impl Page {
    pub(crate) async fn attach(link: Arc<Link>, tab: &str, shared: Shared) -> Result<Self, Error> {
        let target = json!({"targetId": tab, "flatten": true});
        let answer = link.wire.ask("Target.attachToTarget", target).await?;
        let session = text(&answer["sessionId"]);
        let page = Self {
            condition: link.wire.attach(&session),
            link,
            shared,
            session,
            tab: tab.into(),
        };
        // Events of dialogs need the first. With the second a tab in the background
        // acts as if it had the focus. A light browser may have neither.
        for (method, params) in [
            ("Page.enable", json!({})),
            (
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            ),
        ] {
            match page.ask(method, params).await {
                Ok(_) | Err(Fail::Refused { .. } | Fail::Unsupported(_) | Fail::Dialog(_)) => {}
                Err(fail) => return Err(fail.into()),
            }
        }
        Ok(page)
    }

    /// The id of this tab, for [`Browser::page`](crate::Browser::page).
    #[must_use]
    pub fn tab(&self) -> &str {
        &self.tab
    }

    /// Whether the tab is gone, as one that a page has closed itself.
    #[must_use]
    pub fn is_gone(&self) -> bool {
        self.condition.borrow().gone
    }

    /// Close the tab.
    ///
    /// # Errors
    /// The browser refused or is gone.
    pub async fn close(self) -> Result<(), Error> {
        let _turn = self.shared.turn.lock().await;
        if !self.shared.current(&self.tab) {
            return Err(Error::Closed);
        }
        self.link.before_close().await;
        let target = json!({"targetId": self.tab});
        self.link.wire.ask("Target.closeTarget", target).await?;
        self.link.forget(&self.tab, &self.shared);
        Ok(())
    }

    pub(crate) async fn ask(&self, method: &'static str, params: Value) -> Result<Value, Fail> {
        let dialog = self.condition.borrow().dialog.clone();
        if let Some(dialog) = dialog {
            return Err(Fail::Dialog(dialog));
        }
        let wire = &self.link.wire;
        let reply = wire.send(Some(&self.session), method, params)?;
        reply.get(Some(&self.condition)).await
    }

    /// Send this without waiting for its answer.
    pub(crate) fn tell(&self, method: &'static str, params: Value) {
        // A page that is gone has nothing left to be told.
        self.link
            .wire
            .send(Some(&self.session), method, params)
            .ok();
    }

    /// Send all of these at once and then wait for the answers.
    pub(crate) async fn ask_all(
        &self,
        method: &'static str,
        all: impl IntoIterator<Item = Value>,
    ) -> Result<(), Fail> {
        for reply in self.send_all(method, all)? {
            reply.get(Some(&self.condition)).await?;
        }
        Ok(())
    }

    fn send_all(
        &self,
        method: &'static str,
        all: impl IntoIterator<Item = Value>,
    ) -> Result<Vec<Reply>, Fail> {
        let mut replies = Vec::new();
        for params in all {
            match self.link.wire.send(Some(&self.session), method, params) {
                Ok(reply) => replies.push(reply),
                // The ones before it have left.
                Err(Fail::Closed) if !replies.is_empty() => return Err(Fail::Lost),
                Err(fail) => return Err(fail),
            }
        }
        Ok(replies)
    }

    /// The only command that a page takes while a dialog is open.
    pub(crate) async fn answer(&self, params: Value) -> Result<Value, Fail> {
        let (wire, method) = (&self.link.wire, "Page.handleJavaScriptDialog");
        wire.send(Some(&self.session), method, params)?
            .get(None)
            .await
    }

    pub(crate) async fn frames(&self) -> Result<Vec<Frame>, Fail> {
        Ok(frames(&self.ask("Page.getFrameTree", json!({})).await?))
    }

    /// The world beside a frame. `None` where a browser has none.
    pub(crate) async fn world(&self, frame: &str) -> Result<Option<i64>, Fail> {
        let params = json!({"frameId": frame, "worldName": WORLD});
        match self.ask("Page.createIsolatedWorld", params).await {
            Ok(answer) => Ok(answer["executionContextId"].as_i64()),
            Err(Fail::Unsupported(_)) => Ok(None),
            Err(fail) => Err(fail),
        }
    }

    /// Evaluate this in a frame. What it holds on to belongs to `group`.
    pub(crate) async fn run(
        &self,
        frame: &Frame,
        script: &str,
        group: &str,
        by_value: bool,
    ) -> Result<Value, Fail> {
        let mut params = json!({"returnByValue": by_value, "objectGroup": group});
        let world = self.world(&frame.id).await?;
        if world.is_none() && frame.parent.is_some() {
            // Without a world this would run in the page and not in the frame.
            params["objectId"] = self.inside(&frame.id, group).await?;
            params["functionDeclaration"] = format!("function() {{ return {script}; }}").into();
            return self.ask("Runtime.callFunctionOn", params).await;
        }
        params["expression"] = script.into();
        if let Some(world) = world {
            params["contextId"] = world.into();
        }
        self.ask("Runtime.evaluate", params).await
    }

    /// A handle on the document in a frame.
    async fn inside(&self, frame: &str, group: &str) -> Result<Value, Fail> {
        let owner = json!({"frameId": frame});
        let owner = self.ask("DOM.getFrameOwner", owner).await?;
        let holder = json!({"backendNodeId": owner["backendNodeId"], "depth": 0});
        let holder = self.ask("DOM.describeNode", holder).await?;
        let document = &holder["node"]["contentDocument"]["backendNodeId"];
        if document.is_null() {
            return Err(Fail::Refused {
                code: 0,
                message: "the browser does not open this frame".into(),
            });
        }
        let params = json!({"backendNodeId": document, "objectGroup": group});
        let mut document = self.ask("DOM.resolveNode", params).await?;
        Ok(document["object"]["objectId"].take())
    }

    /// The frames in the page that a person can see. A frame counts as seen where
    /// the browser cannot tell.
    async fn shown<'a>(&self, frames: &'a [Frame]) -> Result<Vec<&'a Frame>, Fail> {
        let mut shown = Vec::new();
        let mut hidden = HashSet::new();
        // Frames come after the one that holds them.
        for frame in frames {
            let Some(parent) = &frame.parent else {
                continue;
            };
            let seen = !hidden.contains(parent)
                && match self.holder_shown(&frame.id, parent).await {
                    Ok(seen) => seen,
                    Err(Fail::Refused { .. } | Fail::Unsupported(_)) => true,
                    Err(fail) => return Err(fail),
                };
            if seen {
                shown.push(frame);
            } else {
                hidden.insert(&frame.id);
            }
        }
        Ok(shown)
    }

    async fn holder_shown(&self, frame: &str, parent: &str) -> Result<bool, Fail> {
        let owner = json!({"frameId": frame});
        let owner = self.ask("DOM.getFrameOwner", owner).await?;
        self.node_shown(&owner["backendNodeId"], parent).await
    }

    /// Whether an element in the document of `frame` can be seen there.
    async fn node_shown(&self, node: &Value, frame: &str) -> Result<bool, Fail> {
        let handles = Handles::look(self);
        let mut params = json!({"backendNodeId": node, "objectGroup": handles.group});
        if let Some(world) = self.world(frame).await? {
            params["executionContextId"] = world.into();
        }
        let holder = self.ask("DOM.resolveNode", params).await?;
        let params = json!({"objectId": holder["object"]["objectId"],
            "functionDeclaration": SHOWN, "returnByValue": true});
        let seen = result(self.ask("Runtime.callFunctionOn", params).await?)?;
        Ok(seen != false)
    }

    /// Frames in other processes can be absent from both the frame tree and
    /// the accessibility tree. Check their owners in the document itself.
    async fn outside_frames(
        &self,
        frames: &[Frame],
        shown: &[&Frame],
    ) -> Result<Vec<Missed>, Fail> {
        let whole = json!({"depth": -1, "pierce": true});
        let answer = self.ask("DOM.getDocument", whole).await?;
        let mut missing = Vec::new();
        for (node, holder) in outside(&answer["root"], frames) {
            if holder.parent.is_some() && !shown.iter().any(|frame| frame.id == holder.id) {
                continue;
            }
            match self.node_shown(&node["backendNodeId"], &holder.id).await {
                Ok(false) => {}
                Ok(true) | Err(Fail::Refused { .. } | Fail::Unsupported(_)) => {
                    missing.push(missed_frame(node));
                }
                Err(fail) => return Err(fail),
            }
        }
        Ok(missing)
    }

    async fn read_frame(&self, frame: &Frame, markup: bool) -> Result<Value, Fail> {
        let script = format!("{READ}({markup})");
        // Only a frame may need a handle.
        let handles = frame.parent.as_ref().map(|_| Handles::look(self));
        let group = handles.as_ref().map_or(HANDLES, |handles| &handles.group);
        result(self.run(frame, &script, group, true).await?)
    }

    /// One pass over the page. `None` when it moved on to another document meanwhile.
    async fn read(&self, want: &Want) -> Result<Option<Look>, Fail> {
        let frames = self.frames().await?;
        let Some(top) = frames.first() else {
            return Ok(None);
        };
        let mut missed = Vec::new();
        let first = self.read_frame(top, want.markup).await?;
        let mut words = text(&first["text"]);
        let mut has_frames = first["hasFrames"] == true;
        let mut drawn = first["drawn"].as_u64().unwrap_or_default();
        let mut inner = HashMap::new();
        let shown = self.shown(&frames).await?;
        // Frames whose words did not come. Their elements may come all the same.
        let mut refused = HashSet::new();
        for frame in &shown {
            match self.read_frame(frame, false).await {
                Ok(read) => {
                    has_frames |= read["hasFrames"] == true;
                    drawn += read["drawn"].as_u64().unwrap_or_default();
                    inner.insert(frame.id.as_str(), text(&read["text"]));
                }
                Err(Fail::Refused { .. }) => {
                    refused.insert(frame.id.as_str());
                    let address = frame.address.clone();
                    missed.push(Missed::Frame { address });
                }
                Err(Fail::Unsupported(part)) => {
                    let part = Missed::Unsupported { part };
                    if !missed.contains(&part) {
                        missed.push(part);
                    }
                }
                Err(fail) => return Err(fail),
            }
        }
        for frame in &shown {
            if let Some(text) = inner.get(&*frame.id).filter(|text| !text.is_empty()) {
                words.push('\n');
                words.push_str(text);
            }
        }
        let mut elements = self.elements(&frames, &refused, &mut missed).await?;
        if has_frames {
            match self.outside_frames(&frames, &shown).await {
                Ok(parts) => {
                    for part in parts {
                        if !missed.contains(&part) {
                            missed.push(part);
                        }
                    }
                }
                Err(Fail::Unsupported(part)) => missed.push(Missed::Unsupported { part }),
                Err(Fail::Refused { .. }) => missed.push(Missed::Frame {
                    address: String::new(),
                }),
                Err(fail) => return Err(fail),
            }
        }
        let picture = match want.picture {
            Some(shot) => self.picture(shot, &mut missed).await?,
            None => None,
        };
        self.find_closed(&mut missed).await?;

        let found = elements.len();
        if let Some(left) = want.elements.and_then(|most| found.checked_sub(most))
            && left > 0
        {
            elements.truncate(found - left);
            missed.push(Missed::Elements { left });
        }
        match cut(&mut words, want.text) {
            0 => {}
            left => missed.push(Missed::Text { left }),
        }
        if let Ok(areas @ 1..) = usize::try_from(drawn) {
            missed.push(Missed::Drawn { areas });
        }
        let now = self.frames().await?;
        if now.first().map(|frame| &frame.document) != Some(&top.document) {
            return Ok(None);
        }
        Ok(Some(Look {
            address: text(&first["address"]),
            title: text(&first["title"]),
            text: words,
            markup: first["markup"].as_str().map(Into::into),
            picture,
            view: serde_json::from_value::<View>(first["view"].clone()).ok(),
            dialog: None,
            completeness: Completeness {
                read: elements.len(),
                found,
                missed,
            },
            elements,
        }))
    }

    async fn elements(
        &self,
        frames: &[Frame],
        // These are listed as missed already.
        refused: &HashSet<&str>,
        missed: &mut Vec<Missed>,
    ) -> Result<Vec<Element>, Fail> {
        let mut trees: HashMap<&str, Tree> = HashMap::new();
        for (at, frame) in frames.iter().enumerate() {
            let params = json!({"frameId": frame.id});
            let tree = match self.ask("Accessibility.getFullAXTree", params).await {
                Ok(answer) => accessible(&answer, &frame.document),
                Err(Fail::Unsupported(part)) => {
                    missed.push(Missed::Unsupported { part });
                    let whole = json!({"depth": -1, "pierce": true});
                    let answer = self.ask("DOM.getDocument", whole).await?;
                    let inner = documents(&answer["root"]);
                    for frame in frames {
                        let root = match inner.get(&*frame.id) {
                            Some(root) => *root,
                            None if frame.parent.is_none() => &answer["root"],
                            // It is listed as missed below.
                            None => continue,
                        };
                        let mut tree = tagged(root, &frame.document);
                        match self.read_fields(frame, &mut tree).await {
                            Ok(()) => {}
                            // The fields then have no value, and the look says why.
                            Err(Fail::Unsupported(part)) => {
                                let part = Missed::Unsupported { part };
                                if !missed.contains(&part) {
                                    missed.push(part);
                                }
                            }
                            Err(Fail::Refused { .. }) if frame.parent.is_some() => continue,
                            Err(fail) => return Err(fail),
                        }
                        trees.insert(&frame.id, tree);
                    }
                    break;
                }
                Err(Fail::Refused { .. }) if at > 0 => continue,
                Err(fail) => return Err(fail),
            };
            trees.insert(&frame.id, tree);
        }
        // Which frame stands in which element. The innermost ones are filled in first.
        let mut places: HashMap<&str, HashMap<usize, &str>> = HashMap::new();
        for frame in frames {
            let Some(tree) = trees.get(&*frame.id) else {
                continue;
            };
            for (place, node) in &tree.frames {
                let params = json!({"backendNodeId": node, "depth": 0});
                let node = match self.ask("DOM.describeNode", params).await {
                    Ok(mut answer) => answer["node"].take(),
                    Err(Fail::Refused { .. } | Fail::Unsupported(_)) => Value::Null,
                    Err(fail) => return Err(fail),
                };
                let inside = frames.iter().find(|inside| {
                    node["frameId"] == *inside.id && trees.contains_key(&*inside.id)
                });
                if let Some(inside) = inside {
                    places
                        .entry(&frame.id)
                        .or_default()
                        .insert(*place, &inside.id);
                    continue;
                }
                if node["frameId"]
                    .as_str()
                    .is_some_and(|id| refused.contains(id))
                {
                    continue;
                }
                missed.push(missed_frame(&node));
            }
        }
        // Frames come after the one that holds them, so going back fills from the inside.
        let mut done: HashMap<&str, Vec<Element>> = HashMap::new();
        for frame in frames.iter().rev() {
            let Some(tree) = trees.remove(&*frame.id) else {
                continue;
            };
            let inner = places.remove(&*frame.id).unwrap_or_default();
            let inner = inner
                .into_iter()
                .filter_map(|(place, inside)| Some((place, done.remove(inside)?)))
                .collect();
            done.insert(&frame.id, tree.with(inner));
        }
        Ok(frames
            .first()
            .and_then(|top| done.remove(&*top.id))
            .unwrap_or_default())
    }

    /// Fill in what the fields of a tree from tags hold now.
    async fn read_fields(&self, frame: &Frame, tree: &mut Tree) -> Result<(), Fail> {
        if tree.fields.is_empty() {
            return Ok(());
        }
        let world = self.world(&frame.id).await?;
        let handles = Handles::look(self);
        let asked = tree.fields.iter().map(|(_, node)| {
            let mut params = json!({"backendNodeId": node, "objectGroup": handles.group});
            if let Some(world) = world {
                params["executionContextId"] = world.into();
            }
            params
        });
        let replies = self.send_all("DOM.resolveNode", asked)?;
        let (mut places, mut fields) = (Vec::new(), Vec::new());
        for ((place, _), reply) in tree.fields.iter().zip(replies) {
            match reply.get(Some(&self.condition)).await {
                Ok(answer) => {
                    places.push(*place);
                    fields.push(json!({"objectId": answer["object"]["objectId"]}));
                }
                // The page has taken this field away meanwhile.
                Err(Fail::Refused { .. }) => {}
                Err(fail) => return Err(fail),
            }
        }
        let Some(first) = fields.first() else {
            return Ok(());
        };
        let params = json!({"objectId": first["objectId"], "functionDeclaration": LIVE,
            "arguments": fields, "returnByValue": true});
        let now = result(self.ask("Runtime.callFunctionOn", params).await?)?;
        for (place, now) in places.iter().zip(now.as_array().into_iter().flatten()) {
            let element = &mut tree.elements[*place];
            element.value = now["value"].as_str().map(Into::into);
            element.states.extend(now["state"].as_str().map(Into::into));
        }
        Ok(())
    }

    async fn picture(&self, shot: Shot, missed: &mut Vec<Missed>) -> Result<Option<Picture>, Fail> {
        let params = json!({"format": "png", "captureBeyondViewport": shot == Shot::Whole});
        let params = if shot == Shot::Whole {
            let size = match self.ask("Page.getLayoutMetrics", json!({})).await {
                Ok(mut answer) => answer["cssContentSize"].take(),
                Err(Fail::Unsupported(_)) => Value::Null,
                Err(fail) => return Err(fail),
            };
            // Without the size a picture would show the view and pass for the whole page.
            if !(size["width"].is_number() && size["height"].is_number()) {
                let part = "Page.getLayoutMetrics".into();
                missed.push(Missed::Unsupported { part });
                return Ok(None);
            }
            let clip = json!({"x": 0, "y": 0, "width": size["width"], "height": size["height"], "scale": 1});
            let mut params = params;
            params["clip"] = clip;
            params
        } else {
            params
        };
        match self.ask("Page.captureScreenshot", params).await {
            Ok(answer) => {
                let data = answer["data"].as_str().unwrap_or_default();
                let bytes = BASE64_STANDARD
                    .decode(data)
                    .map_err(|error| Fail::Refused {
                        code: 0,
                        message: format!("the picture is broken: {error}"),
                    })?;
                Ok(Some(Picture {
                    mime: "image/png".into(),
                    bytes,
                }))
            }
            Err(Fail::Unsupported(part)) => {
                missed.push(Missed::Unsupported { part });
                Ok(None)
            }
            Err(fail) => Err(fail),
        }
    }

    /// Parts that a script cannot enter, even beside the page.
    async fn find_closed(&self, missed: &mut Vec<Missed>) -> Result<(), Fail> {
        let params = json!({"computedStyles": []});
        match self.ask("DOMSnapshot.captureSnapshot", params).await {
            Ok(answer) => {
                let parts = closed_parts(&answer);
                if parts > 0 {
                    missed.push(Missed::Closed { parts });
                }
                Ok(())
            }
            Err(Fail::Unsupported(part)) => {
                missed.push(Missed::Unsupported { part });
                Ok(())
            }
            Err(fail) => Err(fail),
        }
    }

    async fn holds(&self, until: &Until) -> Result<bool, Fail> {
        let frames = self.frames().await?;
        let Some(top) = frames.first() else {
            return Ok(false);
        };
        let read = self.read_frame(top, false).await?;
        let (words, absent) = match until {
            Until::Loaded => return Ok(read["state"] == "complete"),
            Until::Address(part) => return Ok(text(&read["address"]).contains(part)),
            Until::Text(words) => (words, false),
            Until::NoText(words) => (words, true),
        };
        if text(&read["text"]).contains(words) {
            return Ok(!absent);
        }
        let shown = self.shown(&frames).await?;
        for frame in &shown {
            match self.read_frame(frame, false).await {
                Ok(read) if text(&read["text"]).contains(words) => return Ok(!absent),
                Ok(_) => {}
                // The words may still come elsewhere. That they are gone cannot be told.
                Err(Fail::Refused { .. } | Fail::Unsupported(_)) if !absent => {}
                Err(fail) => return Err(fail),
            }
        }
        Ok(absent && self.outside_frames(&frames, &shown).await?.is_empty())
    }
}

fn missed_frame(node: &Value) -> Missed {
    let attributes = node["attributes"].as_array().map_or(&[][..], Vec::as_slice);
    let source = attributes.chunks(2).find(|pair| pair[0] == "src");
    let address = source
        .and_then(|pair| pair.get(1))
        .map(text)
        .unwrap_or_default();
    Missed::Frame { address }
}

/// The value of a script, or what it threw.
pub fn result(mut answer: Value) -> Result<Value, Fail> {
    match answer.get("exceptionDetails") {
        None => Ok(answer["result"]["value"].take()),
        Some(thrown) => Err(Fail::Refused {
            code: 0,
            message: text(
                thrown["exception"]
                    .get("description")
                    .unwrap_or(&thrown["text"]),
            ),
        }),
    }
}

impl Surface for Page {
    fn hands(&self) -> &Hands {
        &self.shared.hands
    }

    fn look<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Look, Error>> {
        Box::pin(async move {
            let mut refused = Fail::Late;
            for _ in 0..3 {
                match self.read(want).await {
                    Ok(Some(look)) => return Ok(look),
                    Ok(None) => {}
                    // The document went away under the question.
                    Err(fail @ Fail::Refused { .. }) => refused = fail,
                    Err(Fail::Dialog(dialog)) => {
                        return Ok(Look {
                            dialog: Some(dialog),
                            completeness: Completeness {
                                missed: vec![Missed::Dialog],
                                ..Completeness::default()
                            },
                            ..Look::default()
                        });
                    }
                    Err(fail) => return Err(fail.into()),
                }
                sleep(Duration::from_millis(100)).await;
            }
            Err(refused.into())
        })
    }

    fn act<'a>(&'a self, lease: &'a Lease, act: &'a Act) -> BoxFuture<'a, Result<Done, Error>> {
        Box::pin(self.operate(lease, act))
    }

    fn wait<'a>(&'a self, until: &'a Until, limit: Duration) -> BoxFuture<'a, Result<(), Error>> {
        Box::pin(async move {
            let holds = async {
                loop {
                    match self.holds(until).await {
                        Ok(true) => return Ok(()),
                        Ok(false) | Err(Fail::Refused { .. }) => {}
                        Err(fail) => return Err(fail.into()),
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            };
            tokio::time::timeout(limit, holds)
                .await
                .unwrap_or(Err(Error::Late))
        })
    }
}
