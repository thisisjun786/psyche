// SPDX-License-Identifier: AGPL-3.0-only
//! Does the acts on one tab.
use crate::{
    keys,
    page::{HANDLES, Handles, Page, result},
    read::parse,
    wire::{Fail, PATIENCE, text},
};
use psys_surface::{Act, Button, Done, ElementId, Error, Lease, Target};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

/// Tells whether a click that meets `hit` misses this element.
const MISSES: &str = r"function(hit) {
  const e = this.nodeType === 1 ? this : this.parentElement;
  const over = hit?.nodeType === 1 ? hit : hit?.parentElement;
  if (!e || !over) return false;
  for (let n = over; n; n = n.assignedSlot ?? n.parentNode ?? n.host) if (n === e) return false;
  const label = over.closest('label');
  if (label && (label.control === e || label === e.closest('label'))) return false;
  // A click on an icon that lets clicks through is for what holds it. One on a control is not.
  if (e.matches('a,button,input,select,textarea,summary,[tabindex],[onclick],[contenteditable]')
    || /^(button|link|checkbox|radio|switch|tab|menuitem.*|option|textbox|combobox|slider)$/.test(e.role ?? e.getAttribute('role'))) return true;
  for (let n = e; n && n !== document.body; n = n.assignedSlot ?? n.parentNode ?? n.host) if (n === over) return false;
  return true;
}";

/// Names an element for a person, such as `<div#menu.open>`.
const NAME: &str = r"function() {
  const e = this.nodeType === 1 ? this : this.parentElement;
  return e ? '<' + e.localName + (e.id ? '#' + e.id : '') + [...e.classList].map(c => '.' + c).join('') + '>' : '';
}";

/// The element with the focus in one document.
const FOCUSED: &str = r"(() => {
  let e = document.activeElement;
  while (e?.shadowRoot?.activeElement) e = e.shadowRoot.activeElement;
  return e;
})()";

/// Puts the cursor in this field or tells why it cannot.
const PLACE: &str = r"function(replace, text) {
  let e = this.nodeType === 3 ? this.parentElement : this;
  if (!e?.isConnected) return 'gone';
  if (!e.isContentEditable && !/^(INPUT|TEXTAREA)$/.test(e.tagName)) return 'no text field';
  if (e.matches(':disabled') || e.readOnly) return 'the field is locked';
  if (e.isContentEditable) while (e.parentElement?.isContentEditable) e = e.parentElement;
  e.focus();
  if (e.getRootNode().activeElement !== e) return 'the field cannot take the cursor now';
  if (e.tagName === 'INPUT' && /^(date|time|datetime-local|month|week|color|range)$/.test(e.type)) {
    // These fields replace a value they do not take, so a copy tries it first.
    const copy = e.cloneNode();
    copy.value = text;
    const wrong = e.type === 'range' ? Number(copy.value) !== Number(text)
      : e.type === 'color' ? copy.value === '#000000' && !/^(#000(000)?|black)$/i.test(text)
      : text && !copy.value;
    if (wrong) return 'the field does not take this value';
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(e, text);
    e.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    e.dispatchEvent(new Event('change', { bubbles: true }));
    return 'set';
  }
  if (e.select) {
    if (replace) e.select();
    else try { e.setSelectionRange(e.value.length, e.value.length); } catch {}
  } else {
    const range = getSelection();
    range.selectAllChildren(e);
    if (!replace) range.collapseToEnd();
  }
  return '';
}";

const CHOOSE: &str = r"function(wanted) {
  if (!this.isConnected) return 'gone';
  if (this.tagName !== 'SELECT') return 'this is not a list of options';
  if (this.matches(':disabled')) return 'the list is locked';
  const options = [...this.options];
  const option = options.find(o => o.label.trim() === wanted.trim()) ?? options.find(o => o.value === wanted);
  if (!option) return 'no such option. There are: ' + options.map(o => o.label.trim()).join(', ');
  if (option.matches(':disabled')) return 'the option is locked';
  this.focus();
  option.selected = true;
  this.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
  return '';
}";

/// How far everything below this point is scrolled: the page, each box that holds
/// what is there, and the same inside a frame that this document may read.
const SCROLLED: &str = r"((x, y) => {
  const far = [];
  const walk = (page, x, y) => {
    far.push(page.defaultView.scrollX, page.defaultView.scrollY);
    let e = page.elementFromPoint(x, y);
    for (let in_; (in_ = e?.shadowRoot?.elementFromPoint(x, y)) && in_ !== e;) e = in_;
    for (let n = e; n; n = n.assignedSlot ?? n.parentNode ?? n.host)
      if (n.nodeType === 1) far.push(n.scrollLeft, n.scrollTop);
    let inner = null;
    try { inner = e?.contentDocument; } catch {}
    if (!inner?.defaultView) return;
    const box = e.getBoundingClientRect();
    walk(inner, x - box.left - e.clientLeft, y - box.top - e.clientTop);
  };
  walk(document, x, y);
  return far;
})";

/// The browser answers a turn of the wheel before it moves anything, and then may glide.
/// This is how long the first movement may take to show, and how long all of it.
const STIRS: Duration = Duration::from_millis(400);
const GLIDES: Duration = Duration::from_secs(2);
/// Two looks this far apart that agree tell that it stands still.
const LOOKS: Duration = Duration::from_millis(50);

/// An element that is still on the page.
struct Node {
    id: i64,
    frame: String,
}

/// Where a move in the history ends.
enum Goal {
    Entry(i64),
    AnotherDocument(Option<String>),
}

/// Input that left without an answer may have arrived.
fn sent(fail: Fail) -> Error {
    match fail {
        Fail::Late => Error::Unknown("the page did not answer in time".into()),
        Fail::Lost => Error::Unknown("the page closed or the connection ended".into()),
        fail => fail.into(),
    }
}

/// The connection failed after a part of the act, so that part may show. A
/// reason such as a covered element stays as it is, since the input never left.
fn partly(error: Error) -> Error {
    match error {
        Error::Late => sent(Fail::Late),
        Error::Closed => sent(Fail::Lost),
        error => error,
    }
}

/// Why the browser could not use a node.
fn about_node(fail: Fail) -> Error {
    match &fail {
        Fail::Refused { message, .. } => {
            if message.contains("with given id") || message.contains("detached") {
                Error::Gone
            } else if message.contains("layout object") || message.contains("content quads") {
                Error::Hidden
            } else {
                fail.into()
            }
        }
        _ => fail.into(),
    }
}

impl Page {
    pub(crate) async fn operate(&self, lease: &Lease, act: &Act) -> Result<Done, Error> {
        if let Act::Answer { accept, text } = act {
            self.may(lease, false)?;
            return self.close_dialog(*accept, text.as_deref()).await;
        }
        // One act at a time, since the end of an act releases every handle.
        let _turn = self.shared.turn.lock().await;
        let _handles = Handles::new(self, HANDLES);
        let open = self.condition.borrow().dialog.clone();
        if let Some(dialog) = open {
            return Err(Error::Dialog(dialog));
        }
        match self.input(lease, act).await {
            // It opened after the input had left. The input itself is done.
            Err(Outcome::Opened) | Ok(()) => Ok(Done {
                dialog: self.condition.borrow().dialog.clone(),
            }),
            Err(Outcome::Failed(error)) => Err(error),
        }
    }

    /// The lease, asked right before input leaves.
    fn may(&self, lease: &Lease, begun: bool) -> Result<(), Error> {
        lease
            .check(&self.shared.hands)
            .map_err(|why| Error::Yielded { why, begun })
    }

    async fn input(&self, lease: &Lease, act: &Act) -> Result<(), Outcome> {
        match act {
            Act::Navigate { address } => {
                self.may(lease, false)?;
                let params = json!({"url": address});
                let answer = self.ask("Page.navigate", params).await.map_err(opened)?;
                match answer["errorText"].as_str() {
                    None | Some("") => Ok(()),
                    Some(error) => Err(Error::Refused(error.into()).into()),
                }
            }
            Act::Back => self.travel(lease, -1).await,
            Act::Forward => self.travel(lease, 1).await,
            Act::Reload => {
                let before = self.document().await?;
                self.may(lease, false)?;
                let asked = self.ask("Page.reload", json!({})).await;
                asked.map_err(opened)?;
                self.arrive(&Goal::AnotherDocument(before)).await
            }
            Act::Click { count: 0, .. } => {
                Err(Error::Refused("a click counts from one".into()).into())
            }
            Act::Click { at, button, count } => {
                let (point, moved) = self.point(lease, at).await?;
                self.click(lease, point, moved, *button, *count).await
            }
            Act::Type {
                text,
                into,
                replace,
            } => self.enter(lease, text, into.as_ref(), *replace).await,
            Act::Press { key, with } => {
                let events = keys::press(key, with)
                    .ok_or_else(|| Error::Refused(format!("there is no key {key}")))?;
                self.may(lease, false)?;
                self.fire("Input.dispatchKeyEvent", events, false).await
            }
            Act::Scroll { at, right, down } => {
                let ((x, y), moved) = match at {
                    Some(at) => self.point(lease, at).await?,
                    None => {
                        let (width, height, ..) = self.view().await?;
                        ((width / 2.0, height / 2.0), false)
                    }
                };
                let before = timeout(STIRS, self.scrolled(x, y))
                    .await
                    .ok()
                    .and_then(Result::ok);
                self.may(lease, moved)?;
                let wheel =
                    json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": right, "deltaY": down});
                self.fire("Input.dispatchMouseEvent", [wheel], moved)
                    .await?;
                // The wheel has turned. Whatever this cannot tell, the next look does.
                timeout(GLIDES, self.settle(x, y, before)).await.ok();
                Ok(())
            }
            Act::Choose { from, option } => {
                let node = self.node(from).await?;
                let list = self.found(&node).await?;
                let option = json!([{"value": option}]);
                match self.change(lease, list, CHOOSE, option).await?.as_str() {
                    None | Some("") => Ok(()),
                    Some(why) => Err(Error::Refused(why.into()).into()),
                }
            }
            Act::Answer { .. } => Ok(()),
        }
    }

    async fn scrolled(&self, x: f64, y: f64) -> Result<Value, Fail> {
        let frames = self.frames().await?;
        let page = frames.first().ok_or(Fail::Closed)?;
        let script = format!("{SCROLLED}({x}, {y})");
        result(self.run(page, &script, HANDLES, true).await?)
    }

    /// Wait until what was scrolled stands still, so that the next look sees where it
    /// ended. At the end of a page nothing moves, and then this gives up soon. So it does
    /// if a busy page could not say where it stood `before`.
    async fn settle(&self, x: f64, y: f64, before: Option<Value>) -> Result<(), Fail> {
        let start = Instant::now();
        let mut last = before.clone();
        loop {
            sleep(LOOKS).await;
            let now = Some(self.scrolled(x, y).await?);
            let still = now == last;
            if still && (before.is_some() && now != before || start.elapsed() >= STIRS) {
                return Ok(());
            }
            last = now;
        }
    }

    async fn click(
        &self,
        lease: &Lease,
        (x, y): (f64, f64),
        moved: bool,
        button: Button,
        count: u32,
    ) -> Result<(), Outcome> {
        let (name, down) = keys::button(button);
        for nth in 1..=count {
            let begun = moved || nth > 1;
            self.may(lease, begun)?;
            let event = |kind: &str, buttons: u32| json!({"type": kind, "x": x, "y": y, "button": name, "buttons": buttons, "clickCount": nth});
            let pair = [event("mousePressed", down), event("mouseReleased", 0)];
            let moved = (nth == 1).then(|| json!({"type": "mouseMoved", "x": x, "y": y}));
            // The release leaves with the press, so no button ever stays down.
            let events = moved.into_iter().chain(pair);
            self.fire("Input.dispatchMouseEvent", events, begun).await?;
        }
        Ok(())
    }

    async fn enter(
        &self,
        lease: &Lease,
        text: &str,
        into: Option<&ElementId>,
        replace: bool,
    ) -> Result<(), Outcome> {
        let field = match into {
            Some(into) => Some(self.found(&self.node(into).await?).await?),
            None if replace => Some(self.focused().await.map_err(Error::from)?),
            None => None,
        };
        let begun = field.is_some();
        let place = match field {
            Some(field) => {
                let arguments = json!([{"value": replace}, {"value": text}]);
                match self.change(lease, field, PLACE, arguments).await {
                    // The text may not be there yet, so this is not done.
                    Err(Outcome::Opened) => {
                        let why = "a dialog opened before the text was entered";
                        return Err(Error::Unknown(why.into()).into());
                    }
                    place => place?,
                }
            }
            None => Value::Null,
        };
        match place.as_str() {
            Some("set") => return Ok(()),
            None | Some("") => {}
            Some(why) => return Err(Error::Refused(why.into()).into()),
        }
        self.may(lease, begun)?;
        if text.is_empty() {
            let delete = keys::press("Delete", &[]).filter(|_| replace);
            let delete = delete.into_iter().flatten();
            return self.fire("Input.dispatchKeyEvent", delete, begun).await;
        }
        let text = json!({"text": text});
        self.fire("Input.insertText", [text], begun).await
    }

    /// Send input. `begun` tells whether an earlier part of the act has left.
    async fn fire(
        &self,
        method: &'static str,
        events: impl IntoIterator<Item = Value>,
        begun: bool,
    ) -> Result<(), Outcome> {
        match self.ask_all(method, events).await.map_err(opened) {
            Err(Outcome::Failed(error)) if begun => Err(partly(error).into()),
            done => done,
        }
    }

    async fn history(&self) -> Result<(Value, i64), Error> {
        let history = self.ask("Page.getNavigationHistory", json!({})).await?;
        let now = history["currentIndex"].as_i64().unwrap_or_default();
        Ok((history, now))
    }

    /// Go to a neighbor in the history.
    async fn travel(&self, lease: &Lease, step: i64) -> Result<(), Outcome> {
        let (history, now) = self.history().await?;
        let goal = now + step;
        let entry = usize::try_from(goal)
            .ok()
            .and_then(|goal| history["entries"].get(goal))
            .ok_or_else(|| Error::Refused("the history ends here".into()))?;
        self.may(lease, false)?;
        let params = json!({"entryId": entry["id"]});
        let asked = self.ask("Page.navigateToHistoryEntry", params).await;
        asked.map_err(opened)?;
        self.arrive(&Goal::Entry(goal)).await
    }

    async fn document(&self) -> Result<Option<String>, Error> {
        let frames = self.frames().await?;
        Ok(frames.into_iter().next().map(|frame| frame.document))
    }

    async fn reached(&self, goal: &Goal) -> Result<bool, Error> {
        Ok(match goal {
            Goal::Entry(entry) => self.history().await?.1 == *entry,
            Goal::AnotherDocument(before) => self.document().await? != *before,
        })
    }

    /// The browser answers before it moves. Wait until it has.
    async fn arrive(&self, goal: &Goal) -> Result<(), Outcome> {
        let end = Instant::now() + PATIENCE;
        loop {
            match self.reached(goal).await {
                Ok(true) => return Ok(()),
                Err(Error::Dialog(_)) => return Err(Outcome::Opened),
                Err(Error::Closed) => return Err(sent(Fail::Lost).into()),
                // The old document goes away under the question.
                Ok(false) | Err(_) => {}
            }
            if Instant::now() > end {
                return Err(sent(Fail::Late).into());
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    async fn close_dialog(&self, accept: bool, text: Option<&str>) -> Result<Done, Error> {
        let mut condition = self.condition.clone();
        let before = {
            let now = condition.borrow();
            if now.dialog.is_none() {
                return Err(Error::Refused("no dialog is open".into()));
            }
            now.closed
        };
        let mut params = json!({"accept": accept});
        if let Some(text) = text {
            params["promptText"] = text.into();
        }
        self.answer(params).await.map_err(sent)?;
        let closed = condition.wait_for(|now| now.closed > before);
        // The event comes with the answer. Without it the next look tells.
        timeout(Duration::from_secs(5), closed).await.ok();
        Ok(Done {
            dialog: self.condition.borrow().dialog.clone(),
        })
    }

    /// Find the element, unless its document has gone.
    async fn node(&self, id: &ElementId) -> Result<Node, Error> {
        let (document, id) = parse(id).ok_or(Error::Gone)?;
        let frames = self.frames().await?;
        let frame = frames
            .into_iter()
            .find(|frame| frame.document == document)
            .ok_or(Error::Gone)?;
        Ok(Node {
            id,
            frame: frame.id,
        })
    }

    async fn object(&self, node: i64, world: Option<i64>) -> Result<Value, Fail> {
        let mut params = json!({"backendNodeId": node, "objectGroup": HANDLES});
        if let Some(world) = world {
            params["executionContextId"] = world.into();
        }
        let mut answer = self.ask("DOM.resolveNode", params).await?;
        Ok(answer["object"]["objectId"].take())
    }

    /// A handle on the element in the world beside its frame.
    async fn found(&self, node: &Node) -> Result<Value, Error> {
        let world = self.world(&node.frame).await?;
        self.object(node.id, world).await.map_err(about_node)
    }

    /// A handle on the element that has the focus, in whichever frame it is.
    async fn focused(&self) -> Result<Value, Fail> {
        let frames = self.frames().await?;
        let mut frame = frames.first().ok_or(Fail::Closed)?;
        loop {
            let mut answer = self.run(frame, FOCUSED, HANDLES, false).await?;
            let element = answer["result"]["objectId"].take();
            if element.is_null() {
                return Err(Fail::Refused {
                    code: 0,
                    message: "nothing has the focus".into(),
                });
            }
            let params = json!({"objectId": element, "depth": 0});
            let inside = match self.ask("DOM.describeNode", params).await {
                Ok(node) => node["node"]["frameId"].as_str().map(str::to_owned),
                Err(Fail::Unsupported(_)) => None,
                Err(fail) => return Err(fail),
            };
            // Only an element that holds a frame names one, and frames never hold each other.
            match frames.iter().find(|next| inside.as_ref() == Some(&next.id)) {
                Some(next) if next.id != frame.id => frame = next,
                _ => return Ok(element),
            }
        }
    }

    /// Run a function that changes the element. Everything is ready by now, so
    /// nothing comes between the lease and the command.
    async fn change(
        &self,
        lease: &Lease,
        element: Value,
        function: &str,
        arguments: Value,
    ) -> Result<Value, Outcome> {
        self.may(lease, false)?;
        let changed = self.call_on(element, function, arguments).await;
        match changed.map_err(opened)? {
            // The document is still open, and the page has taken the element out of it.
            Value::String(why) if why == "gone" => Err(Error::Gone.into()),
            told => Ok(told),
        }
    }

    async fn call_on(
        &self,
        object: Value,
        function: &str,
        arguments: Value,
    ) -> Result<Value, Fail> {
        let params = json!({"objectId": object, "functionDeclaration": function,
            "arguments": arguments, "returnByValue": true, "objectGroup": HANDLES});
        result(self.ask("Runtime.callFunctionOn", params).await?)
    }

    /// Size of the view and how far the page is scrolled.
    async fn view(&self) -> Result<(f64, f64, f64, f64), Error> {
        let answer = self.ask("Page.getLayoutMetrics", json!({})).await?;
        let view = &answer["cssLayoutViewport"];
        let number = |name: &str| view[name].as_f64().unwrap_or_default();
        Ok((
            number("clientWidth"),
            number("clientHeight"),
            number("pageX"),
            number("pageY"),
        ))
    }

    /// Where to put the pointer, and whether the page may have moved for it. An
    /// element is brought into view first.
    async fn point(&self, lease: &Lease, at: &Target) -> Result<((f64, f64), bool), Error> {
        let id = match at {
            Target::Point { x, y } => return Ok(((*x, *y), false)),
            Target::Element(id) => id,
        };
        let node = self.node(id).await?;
        let params = json!({"backendNodeId": node.id});
        // This already moves the page under the person.
        self.may(lease, false)?;
        let moved = match self.ask("DOM.scrollIntoViewIfNeeded", params).await {
            Ok(_) => true,
            Err(Fail::Unsupported(_)) => false,
            // The page may have moved.
            Err(fail @ (Fail::Late | Fail::Lost)) => return Err(sent(fail)),
            Err(fail) => return Err(about_node(fail)),
        };
        match self.spot(&node).await {
            Ok(point) => Ok((point, moved)),
            Err(error) if moved => Err(partly(error)),
            Err(error) => Err(error),
        }
    }

    /// The place in view where input meets this element.
    async fn spot(&self, node: &Node) -> Result<(f64, f64), Error> {
        let params = json!({"backendNodeId": node.id});
        let quads = self.ask("DOM.getContentQuads", params).await;
        let quads = quads.map_err(about_node)?;
        let (width, height, left, top) = self.view().await?;
        let (x, y) = quads["quads"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|quad| middle(quad, width, height))
            .ok_or(Error::Hidden)?;
        self.uncovered(node, x, y, (left, top)).await?;
        Ok((x, y))
    }

    /// A click on something that lies above would pass for a click on the element.
    async fn uncovered(
        &self,
        node: &Node,
        x: f64,
        y: f64,
        (left, top): (f64, f64),
    ) -> Result<(), Error> {
        // This one command counts from the top of the page and takes whole numbers.
        let params = json!({"x": (x + left).floor(), "y": (y + top).floor(),
            "ignorePointerEventsNone": false});
        let hit = match self.ask("DOM.getNodeForLocation", params).await {
            Ok(hit) => hit,
            Err(Fail::Refused { .. } | Fail::Unsupported(_)) => return Ok(()),
            Err(fail) => return Err(fail.into()),
        };
        let (Some(over), Some(frame)) = (hit["backendNodeId"].as_i64(), hit["frameId"].as_str())
        else {
            return Ok(());
        };
        let over = Node {
            id: over,
            frame: frame.into(),
        };
        // In the frame of the element, a frame that was hit counts as the element that holds it.
        // A hit outside of that frame always lies above it.
        let above = match self.seen_from(&node.frame, &over).await? {
            None => self.found(&over).await?,
            Some(beside) => {
                let beside = self.found(&beside).await?;
                let element = self.found(node).await?;
                let arguments = json!([{"objectId": beside}]);
                if self.call_on(element, MISSES, arguments).await? != true {
                    return Ok(());
                }
                beside
            }
        };
        let name = self.call_on(above, NAME, json!([])).await?;
        Err(Error::Covered(text(&name)))
    }

    /// The element of `frame` that is this node or holds the frame it is in.
    async fn seen_from(&self, frame: &str, node: &Node) -> Result<Option<Node>, Error> {
        let frames = self.frames().await?;
        let mut node = Node {
            id: node.id,
            frame: node.frame.clone(),
        };
        while node.frame != frame {
            let inside = frames.iter().find(|inside| inside.id == node.frame);
            let Some(parent) = inside.and_then(|inside| inside.parent.clone()) else {
                return Ok(None);
            };
            let params = json!({"frameId": node.frame});
            let owner = self.ask("DOM.getFrameOwner", params).await;
            let owner = owner.map_err(about_node)?;
            let id = owner["backendNodeId"].as_i64().ok_or(Error::Gone)?;
            node = Node { id, frame: parent };
        }
        Ok(Some(node))
    }
}

/// The middle of the part of this area that is in view.
fn middle(quad: &Value, width: f64, height: f64) -> Option<(f64, f64)> {
    let corners: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    let span = |first: usize, most: f64| {
        let along = corners.iter().skip(first).step_by(2);
        let low = along
            .clone()
            .copied()
            .fold(f64::INFINITY, f64::min)
            .max(0.0);
        let high = along.copied().fold(f64::NEG_INFINITY, f64::max).min(most);
        (high > low).then(|| f64::midpoint(low, high))
    };
    Some((span(0, width)?, span(1, height)?))
}

/// Why input stopped.
enum Outcome {
    /// A dialog opened once the input had left.
    Opened,
    Failed(Error),
}

impl From<Error> for Outcome {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// For a command that has left.
fn opened(fail: Fail) -> Outcome {
    match fail {
        Fail::Dialog(_) => Outcome::Opened,
        fail => Outcome::Failed(sent(fail)),
    }
}
