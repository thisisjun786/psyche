// SPDX-License-Identifier: AGPL-3.0-only
//! Turns what macOS tells about its elements into the words of `psys-surface`,
//! which are those of a browser. The same telling gives the same look.
use psys_surface::{Completeness, Dialog, Element, ElementId, Look, Missed, Shot, View, Want};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Raw {
    pub title: String,
    pub address: String,
    elements: Vec<RawElement>,
    scrolled: usize,
    pub unread: Vec<String>,
    view: Option<Size>,
    dialog: Option<Dialog>,
    pub picture: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Size {
    width: f64,
    height: f64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawElement {
    id: String,
    depth: usize,
    role: String,
    subrole: Option<String>,
    title: Option<String>,
    description: Option<String>,
    label: Option<String>,
    placeholder: Option<String>,
    value: Option<Value>,
    enabled: Option<bool>,
    focused: Option<bool>,
    selected: Option<bool>,
    expanded: Option<bool>,
    width: Option<f64>,
    height: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Value {
    Truth(bool),
    Number(f64),
    Text(String),
}

impl Value {
    fn told(&self) -> String {
        match self {
            Self::Truth(truth) => truth.to_string(),
            Self::Number(number) => number.to_string(),
            Self::Text(text) => text.clone(),
        }
    }
}

/// Areas smaller than this are decoration.
const DRAWN: f64 = 64.0;

impl RawElement {
    fn role(&self) -> String {
        let subrole = self.subrole.as_deref().unwrap_or_default();
        let known = match (&*self.role, subrole) {
            ("AXButton", "AXToggle" | "AXSwitch") | ("AXCheckBox", "AXSwitch" | "AXToggle") => {
                "switch"
            }
            ("AXButton" | "AXMenuButton", _) => "button",
            ("AXRadioButton", "AXTabButton") => "tab",
            ("AXRadioButton", _) => "radio",
            ("AXRadioGroup", _) => "radiogroup",
            ("AXCheckBox", _) => "checkbox",
            ("AXPopUpButton" | "AXComboBox", _) => "combobox",
            ("AXTextField", "AXSearchField") => "searchbox",
            ("AXTextField" | "AXTextArea", _) => "textbox",
            ("AXStaticText", _) => "StaticText",
            ("AXWindow", "AXDialog" | "AXSystemDialog") | ("AXSheet", _) => "dialog",
            ("AXTabGroup", _) => "tablist",
            ("AXMenuBar", _) => "menubar",
            ("AXMenuBarItem" | "AXMenuItem", _) => "menuitem",
            ("AXOutline", _) => "tree",
            ("AXRow", "AXOutlineRow") => "treeitem",
            ("AXWebArea", _) => "document",
            ("AXScrollArea" | "AXSplitGroup" | "AXLayoutArea" | "AXLayoutItem", _) => "group",
            ("AXProgressIndicator" | "AXBusyIndicator", _) => "progressbar",
            ("AXIncrementor", _) => "spinbutton",
            ("AXSplitter", _) => "separator",
            (role, _) => return role.strip_prefix("AX").unwrap_or(role).to_lowercase(),
        };
        known.into()
    }

    /// What it is called, from the most to the least exact.
    fn name(&self) -> String {
        let shown = match &self.value {
            Some(Value::Text(text)) if self.role == "AXStaticText" => Some(text),
            _ => None,
        };
        let names = [
            shown,
            self.title.as_ref(),
            self.description.as_ref(),
            self.label.as_ref(),
            self.placeholder.as_ref(),
        ];
        let mut names = names.into_iter().flatten().map(|name| name.trim());
        names
            .find(|name| !name.is_empty())
            .unwrap_or_default()
            .into()
    }

    fn checkable(&self) -> bool {
        matches!(&*self.role, "AXCheckBox" | "AXRadioButton")
            || matches!(self.subrole.as_deref(), Some("AXToggle" | "AXSwitch"))
    }

    fn states(&self) -> Vec<String> {
        let mut states = Vec::new();
        let mut tell = |told: bool, state: &str| {
            if told {
                states.push(state.to_owned());
            }
        };
        tell(self.enabled == Some(false), "disabled");
        tell(self.focused == Some(true), "focused");
        tell(
            self.subrole.as_deref() == Some("AXSecureTextField"),
            "protected",
        );
        tell(self.selected == Some(true), "selected");
        if let Some(expanded) = self.expanded {
            tell(
                true,
                if expanded {
                    "expanded"
                } else {
                    "expanded=false"
                },
            );
        }
        if self.checkable() {
            let checked = match &self.value {
                Some(Value::Truth(true)) => Some("checked"),
                Some(Value::Number(on)) if *on > 1.0 => Some("checked=mixed"),
                Some(Value::Number(on)) if *on > 0.0 => Some("checked"),
                Some(Value::Truth(false) | Value::Number(_)) => Some("checked=false"),
                _ => None,
            };
            tell(checked.is_some(), checked.unwrap_or_default());
        }
        states
    }

    fn element(&self) -> Element {
        let value = self.value.as_ref().map(Value::told);
        Element {
            id: ElementId(self.id.clone()),
            depth: self.depth,
            role: self.role(),
            name: self.name(),
            value: value.filter(|_| self.role != "AXStaticText" && !self.checkable()),
            states: self.states(),
        }
    }

    /// An area without words, so that only a picture shows what is there.
    fn drawn(&self, leaf: bool) -> bool {
        let large = self.width.zip(self.height);
        leaf && matches!(
            &*self.role,
            "AXImage" | "AXGroup" | "AXUnknown" | "AXLayoutArea"
        ) && self.name().is_empty()
            && large.is_some_and(|(width, height)| width >= DRAWN && height >= DRAWN)
    }
}

impl Raw {
    /// Leaves out groups without a name and the words of a button that are its name already.
    pub fn elements(&self) -> Vec<Element> {
        let mut elements: Vec<Element> = Vec::new();
        // For each element above: its depth there, its depth here and its name, if the text shows it.
        let mut above: Vec<(usize, usize, String)> = Vec::new();
        for raw in &self.elements {
            while above.last().is_some_and(|(depth, ..)| *depth >= raw.depth) {
                above.pop();
            }
            let (depth, parent) = above
                .last()
                .map_or((0, ""), |(_, depth, name)| (depth + 1, name));
            let mut element = raw.element();
            element.depth = depth;
            if element.role == "StaticText" && element.name == parent {
                continue;
            }
            if matches!(&*element.role, "group" | "unknown" | "cell")
                && element.name.is_empty()
                && element.value.is_none()
            {
                // What is inside moves up to the parent.
                if depth > 0 {
                    let parent = parent.to_owned();
                    above.push((raw.depth, depth - 1, parent));
                }
                continue;
            }
            let shown = if names_itself(&element.role) {
                element.name.clone()
            } else {
                String::new()
            };
            above.push((raw.depth, depth, shown));
            elements.push(element);
        }
        elements
    }

    fn drawn(&self) -> usize {
        let below = self.elements.iter().skip(1).map(|next| next.depth);
        let below = below.chain([0]);
        let areas = self.elements.iter().zip(below);
        areas
            .filter(|(raw, next)| raw.drawn(*next <= raw.depth))
            .count()
    }

    pub fn look(self, want: &Want) -> Look {
        let mut elements = self.elements();
        let mut words = text(&elements);
        let mut missed = Vec::new();
        let found = elements.len();
        if let Some(left @ 1..) = want.elements.and_then(|most| found.checked_sub(most)) {
            elements.truncate(found - left);
            missed.push(Missed::Elements { left });
        }
        if let Some((at, _)) = want.text.and_then(|most| words.char_indices().nth(most)) {
            missed.push(Missed::Text {
                left: words[at..].chars().count(),
            });
            words.truncate(at);
        }
        if let areas @ 1.. = self.drawn() {
            missed.push(Missed::Drawn { areas });
        }
        if self.scrolled > 0 {
            missed.push(Missed::Scrolled {
                left: self.scrolled,
            });
        }
        let mut parts = self.unread;
        if want.markup {
            parts.push("markup".into());
        }
        if want.picture == Some(Shot::Whole) {
            parts.push("a picture of what has to be scrolled to".into());
        }
        missed.extend(parts.into_iter().map(|part| Missed::Unsupported { part }));
        Look {
            address: self.address,
            title: self.title,
            text: words,
            markup: None,
            picture: None,
            view: self.view.map(|Size { width, height }| View {
                width,
                height,
                left: 0.0,
                top: 0.0,
                page_width: width,
                page_height: height,
            }),
            dialog: self.dialog,
            completeness: Completeness {
                read: elements.len(),
                found,
                missed,
            },
            elements,
        }
    }
}

/// Whether the name of an element stands on it, even with other elements inside.
fn names_itself(role: &str) -> bool {
    matches!(
        role,
        "button" | "link" | "checkbox" | "radio" | "switch" | "tab" | "menuitem"
    )
}

/// The words on the screen, one line for each element that shows some.
///
/// Fields and controls show their own even with other elements inside, such as
/// a link in a note. Everything else with elements inside only holds them.
pub fn text(elements: &[Element]) -> String {
    let mut lines = Vec::new();
    // The depth and the words of each field or control around this element.
    let mut around: Vec<(usize, &str)> = Vec::new();
    for (at, element) in elements.iter().enumerate() {
        while around
            .last()
            .is_some_and(|(depth, _)| *depth >= element.depth)
        {
            around.pop();
        }
        let (shown, own) = match (&*element.role, &element.value) {
            ("textbox" | "searchbox" | "combobox", Some(value)) => (value, true),
            (role, _) if names_itself(role) => (&element.name, true),
            _ => (&element.name, false),
        };
        let next = elements.get(at + 1);
        let holds = next.is_some_and(|next| next.depth > element.depth);
        let told = element.role == "StaticText"
            && around.iter().any(|(_, words)| words.contains(&**shown));
        if !shown.is_empty() && !told && (own || !holds) {
            lines.push(shown.as_str());
        }
        if own {
            around.push((element.depth, shown));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn raw() -> Raw {
        serde_json::from_value(json!({
            "title": "Order", "scrolled": 490, "unread": ["Mail, which does not answer"],
            "view": {"width": 480.0, "height": 560.0},
            "elements": [
                {"id": "r.1.1", "depth": 0, "role": "AXWindow", "subrole": "AXStandardWindow", "title": "Order"},
                {"id": "r.1.2", "depth": 1, "role": "AXGroup"},
                {"id": "r.1.3", "depth": 2, "role": "AXTextField", "description": "City", "value": "Seoul", "focused": true},
                {"id": "r.1.4", "depth": 2, "role": "AXTextField", "subrole": "AXSecureTextField", "title": " ", "label": "Password", "value": "••"},
                {"id": "r.1.5", "depth": 1, "role": "AXButton", "title": "Send", "enabled": false},
                {"id": "r.1.6", "depth": 2, "role": "AXStaticText", "value": "Send"},
                {"id": "r.1.7", "depth": 1, "role": "AXCheckBox", "title": "Gift", "value": 2},
                {"id": "r.1.8", "depth": 1, "role": "AXStaticText", "value": "Nothing yet"},
                {"id": "r.1.9", "depth": 1, "role": "AXGroup", "width": 300.0, "height": 200.0},
                {"id": "r.1.10", "depth": 1, "role": "AXGroup", "width": 10.0, "height": 10.0},
            ],
        }))
        .unwrap()
    }

    #[test]
    fn the_elements_of_a_mac_read_like_those_of_a_browser() {
        let look = raw().look(&Want::default());
        let outline: Vec<String> = look
            .elements
            .iter()
            .map(|e| {
                let (value, states) = (e.value.as_deref().unwrap_or("-"), e.states.join(","));
                format!("{} {} {} {value} {states}", e.depth, e.role, e.name)
            })
            .collect();
        assert_eq!(
            outline,
            [
                "0 window Order - ",
                "1 textbox City Seoul focused",
                "1 textbox Password •• protected",
                "1 button Send - disabled",
                "1 checkbox Gift - checked=mixed",
                "1 StaticText Nothing yet - ",
            ]
        );
        assert_eq!(look.text, "Seoul\n••\nSend\nGift\nNothing yet");
        assert_eq!(look, raw().look(&Want::default()));
    }

    #[test]
    fn a_field_and_a_button_show_their_words_around_what_is_inside() {
        let raw: Raw = serde_json::from_value(json!({"elements": [
            {"id": "1", "depth": 0, "role": "AXWindow", "title": "Mail"},
            {"id": "2", "depth": 1, "role": "AXTextArea", "value": "See the plan today"},
            {"id": "3", "depth": 2, "role": "AXStaticText", "value": "See"},
            {"id": "4", "depth": 2, "role": "AXLink", "title": "the plan"},
            {"id": "5", "depth": 1, "role": "AXButton", "title": "Send"},
            {"id": "6", "depth": 2, "role": "AXImage"},
            {"id": "7", "depth": 1, "role": "AXStaticText", "value": "See"},
        ]}))
        .unwrap();
        assert_eq!(
            text(&raw.elements()),
            "See the plan today\nthe plan\nSend\nSee"
        );
    }

    #[test]
    fn a_group_keeps_the_words_inside_that_are_its_name() {
        let raw: Raw = serde_json::from_value(json!({"elements": [
            {"id": "1", "depth": 0, "role": "AXGroup", "title": "Payment complete"},
            {"id": "2", "depth": 1, "role": "AXStaticText", "value": "Payment complete"},
            {"id": "3", "depth": 1, "role": "AXButton", "title": "Done"},
            {"id": "4", "depth": 2, "role": "AXGroup"},
            {"id": "5", "depth": 3, "role": "AXStaticText", "value": "Done"},
        ]}))
        .unwrap();
        let elements = raw.elements();
        assert_eq!(elements.len(), 3, "a button repeats nothing");
        assert_eq!(text(&elements), "Payment complete\nDone");
    }

    #[test]
    fn what_a_look_leaves_out_is_named() {
        let want = Want {
            elements: Some(2),
            text: Some(3),
            markup: true,
            picture: None,
        };
        let look = raw().look(&want);
        let completeness = look.completeness;
        assert_eq!((completeness.read, completeness.found), (2, 6));
        assert_eq!(look.text, "Seo");
        let unsupported = |part: &str| Missed::Unsupported { part: part.into() };
        assert_eq!(
            completeness.missed,
            [
                Missed::Elements { left: 4 },
                Missed::Text { left: 27 },
                Missed::Drawn { areas: 1 },
                Missed::Scrolled { left: 490 },
                unsupported("Mail, which does not answer"),
                unsupported("markup"),
            ]
        );
    }
}
