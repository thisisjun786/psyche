// SPDX-License-Identifier: AGPL-3.0-only
//! Turns what the browser answers into elements. Nothing here talks to it.
use crate::wire::text;
use psys_surface::{Element, ElementId};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// One document of the page: the page itself, or a frame in its process.
#[derive(Clone, Debug)]
pub struct Frame {
    pub id: String,
    /// Changes with every new document.
    pub document: String,
    /// The frame that holds it.
    pub parent: Option<String>,
    pub address: String,
}

/// Every frame of `Page.getFrameTree`, the page first.
pub fn frames(answer: &Value) -> Vec<Frame> {
    let mut found = Vec::new();
    let mut next = vec![(&answer["frameTree"], None)];
    while let Some((tree, parent)) = next.pop() {
        let frame = &tree["frame"];
        let id = text(&frame["id"]);
        let loader = text(&frame["loaderId"]);
        // The end of it differs between documents in every browser. Some count up from zeros.
        let loader = if loader.is_empty() { &id } else { &loader };
        let start = loader.char_indices().rev().nth(7).map_or(0, |(at, _)| at);
        let document = loader[start..].to_owned();
        let inner = tree["childFrames"].as_array().into_iter().flatten().rev();
        next.extend(inner.map(|tree| (tree, Some(id.clone()))));
        found.push(Frame {
            id,
            document,
            parent,
            address: text(&frame["url"]),
        });
    }
    found
}

/// The document and the node that an id names.
pub fn parse(id: &ElementId) -> Option<(&str, i64)> {
    let (document, node) = id.0.rsplit_once(':')?;
    Some((document, node.parse().ok()?))
}

/// Elements, and the place among them and the node of some.
#[derive(Debug, Default)]
pub struct Tree {
    pub elements: Vec<Element>,
    /// Elements that hold a frame.
    pub frames: Vec<(usize, i64)>,
    /// Fields whose value and choice the tags do not tell. Only the page knows them.
    pub fields: Vec<(usize, i64)>,
}

impl Tree {
    /// Put the trees of frames below the elements that hold them.
    pub fn with(self, mut inner: HashMap<usize, Vec<Element>>) -> Vec<Element> {
        let mut all = Vec::new();
        for (at, element) in self.elements.into_iter().enumerate() {
            let below = element.depth + 1;
            all.push(element);
            for mut element in inner.remove(&at).into_iter().flatten() {
                element.depth += below;
                all.push(element);
            }
        }
        all
    }
}

/// Reads `Accessibility.getFullAXTree`.
pub fn accessible(answer: &Value, document: &str) -> Tree {
    let nodes = answer["nodes"].as_array().map_or(&[][..], Vec::as_slice);
    let by_id: HashMap<&str, &Value> = nodes
        .iter()
        .filter_map(|node| Some((node["nodeId"].as_str()?, node)))
        .collect();
    let mut tree = Tree::default();
    let mut seen = HashSet::new();
    let mut next: Vec<(&Value, usize, String)> = nodes
        .iter()
        .filter(|node| {
            let parent = node["parentId"].as_str();
            parent.is_none_or(|parent| !by_id.contains_key(parent))
        })
        .map(|node| (node, 0, String::new()))
        .rev()
        .collect();
    while let Some((node, depth, above)) = next.pop() {
        if !seen.insert(node["nodeId"].as_str()) {
            continue;
        }
        let role = text(&node["role"]["value"]);
        let name = text(&node["name"]["value"]);
        let silent = node["ignored"] == true
            || matches!(&*role, "InlineTextBox" | "LineBreak")
            || (matches!(&*role, "generic" | "none" | "") && name.is_empty())
            // The words of a button are its name already.
            || (role == "StaticText" && name.trim() == above.trim());
        let (below, heading) = match node["backendDOMNodeId"].as_i64() {
            Some(id) if !silent => {
                if role.starts_with("Iframe") {
                    tree.frames.push((tree.elements.len(), id));
                }
                let value = &node["value"]["value"];
                tree.elements.push(Element {
                    id: ElementId(format!("{document}:{id}")),
                    depth,
                    role,
                    name: name.clone(),
                    value: match value {
                        Value::Null => None,
                        Value::String(value) => Some(value.clone()),
                        other => Some(other.to_string()),
                    },
                    states: states(&node["properties"]),
                });
                (depth + 1, name)
            }
            _ => (depth, above),
        };
        for child in node["childIds"].as_array().into_iter().flatten().rev() {
            if let Some(child) = child.as_str().and_then(|id| by_id.get(id)) {
                next.push((child, below, heading.clone()));
            }
        }
    }
    tree
}

fn states(properties: &Value) -> Vec<String> {
    let mut states = Vec::new();
    for property in properties.as_array().into_iter().flatten() {
        let name = text(&property["name"]);
        let value = match &property["value"]["value"] {
            Value::String(value) => value.clone(),
            other => other.to_string(),
        };
        let told = match &*name {
            "disabled" | "readonly" | "required" | "focused" | "invalid" | "modal" | "busy" => {
                value != "false"
            }
            "checked" | "expanded" | "pressed" | "selected" | "level" | "url" => true,
            _ => false,
        };
        if told && !value.is_empty() {
            states.push(match &*value {
                "true" => name,
                _ => format!("{name}={value}"),
            });
        }
    }
    states
}

/// The documents that `DOM.getDocument` found inside of frames, by frame.
pub fn documents(root: &Value) -> HashMap<&str, &Value> {
    let mut found = HashMap::new();
    let mut next = vec![root];
    while let Some(node) = next.pop() {
        if let (Some(frame), Some(document)) =
            (node["frameId"].as_str(), node.get("contentDocument"))
        {
            found.insert(frame, document);
            next.push(document);
        }
        for part in ["children", "shadowRoots"] {
            next.extend(node[part].as_array().into_iter().flatten());
        }
    }
    found
}

/// The elements in `DOM.getDocument` that hold a frame which is not among `frames`, each
/// with the frame whose document it stands in.
pub fn outside<'a>(root: &'a Value, frames: &'a [Frame]) -> Vec<(&'a Value, &'a Frame)> {
    let mut found = Vec::new();
    let mut next: Vec<_> = frames.first().map(|top| (root, top)).into_iter().collect();
    while let Some((node, holder)) = next.pop() {
        let name = node["nodeName"].as_str().unwrap_or_default();
        let id = node["frameId"].as_str();
        if id.is_some() || name.eq_ignore_ascii_case("iframe") || name.eq_ignore_ascii_case("frame")
        {
            match frames.iter().find(|frame| id == Some(&*frame.id)) {
                Some(inside) => {
                    next.extend(node.get("contentDocument").map(|root| (root, inside)));
                }
                None => found.push((node, holder)),
            }
        }
        for part in ["children", "shadowRoots"] {
            let below = node[part].as_array().into_iter().flatten();
            next.extend(below.rev().map(|node| (node, holder)));
        }
    }
    found
}

/// Reads a document of `DOM.getDocument` for a browser without an accessibility
/// tree. Roles follow from the tags, and whether an element can be seen is not known.
pub fn tagged(root: &Value, document: &str) -> Tree {
    let mut tree = Tree::default();
    // A node, its depth and whether the element above already has its words.
    let mut next = vec![(root, 0, false)];
    while let Some((node, depth, told)) = next.pop() {
        let tag = text(&node["nodeName"]).to_ascii_lowercase();
        if matches!(&*tag, "head" | "script" | "style" | "template" | "noscript") {
            continue;
        }
        let words = text(&node["nodeValue"]);
        let attribute = |name: &str| {
            let mut pairs = node["attributes"].as_array()?.chunks(2);
            let pair = pairs.find(|pair| pair[0] == name)?;
            pair.get(1)?.as_str().map(str::to_owned)
        };
        let mut words_told = false;
        let found = if tag == "#text" {
            (!told && !words.trim().is_empty()).then(|| ("StaticText".into(), words))
        } else {
            attribute("role")
                .or_else(|| role(&tag, attribute("type").as_deref()).map(Into::into))
                .map(|role| {
                    let given = ["aria-label", "alt", "placeholder", "title", "name"];
                    let own = given.iter().find_map(|name| attribute(name));
                    let given_none = own.is_none();
                    let name = own.unwrap_or_else(|| match &*role {
                        "button" | "link" | "heading" | "option" | "cell" | "columnheader" => {
                            words_below(node)
                        }
                        _ => String::new(),
                    });
                    // The words in a text area are what it began with.
                    words_told = tag == "textarea" || given_none && !name.is_empty();
                    (role, name)
                })
        };
        let (below, told) = match (found, node["backendNodeId"].as_i64()) {
            (Some((role, name)), Some(id)) => {
                let told = told || words_told;
                if role == "Iframe" {
                    tree.frames.push((tree.elements.len(), id));
                }
                let field = matches!(&*tag, "input" | "textarea" | "select" | "option");
                if field {
                    tree.fields.push((tree.elements.len(), id));
                }
                tree.elements.push(Element {
                    id: ElementId(format!("{document}:{id}")),
                    depth,
                    role,
                    name,
                    value: attribute("value").filter(|_| !field),
                    states: ["disabled", "required", "readonly"]
                        .iter()
                        .filter(|state| attribute(state).is_some())
                        .map(|state| (*state).into())
                        .collect(),
                });
                (depth + 1, told)
            }
            _ => (depth, told),
        };
        for part in ["children", "shadowRoots"] {
            let children = node[part].as_array().into_iter().flatten().rev();
            next.extend(children.map(|child| (child, below, told)));
        }
    }
    tree
}

/// Counts the closed shadow trees in `DOMSnapshot.captureSnapshot`, which marks
/// every node inside one.
pub fn closed_parts(answer: &Value) -> usize {
    let closed = answer["strings"]
        .as_array()
        .and_then(|strings| strings.iter().position(|string| string == "closed"));
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let mut parts = 0;
    for document in list(&answer["documents"]) {
        let nodes = &document["nodes"];
        let marks = &nodes["shadowRootType"];
        let inside: HashSet<u64> = list(&marks["index"])
            .iter()
            .zip(&list(&marks["value"]))
            .filter(|(_, kind)| closed.is_some_and(|closed| **kind == closed))
            .filter_map(|(node, _)| node.as_u64())
            .collect();
        // Nodes directly below the same host belong to one tree.
        let hosts: HashSet<u64> = inside
            .iter()
            .filter_map(|node| {
                nodes["parentIndex"]
                    .get(usize::try_from(*node).ok()?)?
                    .as_u64()
            })
            .filter(|parent| !inside.contains(parent))
            .collect();
        parts += hosts.len();
    }
    parts
}

fn role(tag: &str, kind: Option<&str>) -> Option<&'static str> {
    Some(match (tag, kind) {
        ("a", _) => "link",
        ("button" | "summary", _) | ("input", Some("button" | "submit" | "reset" | "image")) => {
            "button"
        }
        ("input", Some("hidden")) => return None,
        ("input", Some("checkbox")) => "checkbox",
        ("input", Some("radio")) => "radio",
        ("input" | "textarea", _) => "textbox",
        ("select", _) => "combobox",
        ("option", _) => "option",
        ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", _) => "heading",
        ("img", _) => "image",
        ("table", _) => "table",
        ("tr", _) => "row",
        ("td", _) => "cell",
        ("th", _) => "columnheader",
        ("li", _) => "listitem",
        ("iframe" | "frame", _) => "Iframe",
        _ => return None,
    })
}

fn words_below(node: &Value) -> String {
    let mut words = Vec::new();
    let mut next = vec![node];
    while let Some(node) = next.pop() {
        if node["nodeName"] == "#text" {
            let text = text(&node["nodeValue"]);
            words.extend(text.split_whitespace().map(str::to_owned));
        }
        next.extend(node["children"].as_array().into_iter().flatten().rev());
    }
    words.join(" ")
}

/// Cut to `most` characters and tell how many are left out.
pub fn cut(text: &mut String, most: Option<usize>) -> usize {
    let Some((at, _)) = most.and_then(|most| text.char_indices().nth(most)) else {
        return 0;
    };
    let left = text[at..].chars().count();
    text.truncate(at);
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn outline(elements: &[Element]) -> Vec<String> {
        elements
            .iter()
            .map(|e| {
                format!(
                    "{}{} {} {}",
                    "-".repeat(e.depth),
                    e.role,
                    e.name,
                    e.states.join(",")
                )
            })
            .collect()
    }

    #[test]
    fn ignored_nodes_vanish_and_their_children_stay() {
        let node = |id: &str, role: &str, name: &str, children: Value| {
            json!({"nodeId": id, "role": {"value": role}, "name": {"value": name},
                "childIds": children, "backendDOMNodeId": id.parse::<i64>().unwrap(),
                "ignored": role == "none", "properties": [
                    {"name": "focusable", "value": {"value": true}},
                    {"name": "disabled", "value": {"value": role == "button"}}]})
        };
        let mut nodes = vec![
            node("1", "RootWebArea", "Shop", json!(["2", "5"])),
            node("2", "none", "", json!(["3"])),
            node("3", "button", "Buy", json!(["4"])),
            node("4", "StaticText", "Buy", json!([])),
            node("5", "Iframe", "", json!([])),
        ];
        for (child, parent) in [(1, "1"), (2, "2"), (3, "3"), (4, "1")] {
            nodes[child]["parentId"] = parent.into();
        }
        let tree = accessible(&json!({"nodes": nodes}), "D");
        assert_eq!(tree.frames, [(2, 5)]);
        assert_eq!(tree.elements[1].id, ElementId("D:3".into()));
        let inner = vec![tree.elements[1].clone()];
        assert_eq!(
            outline(&tree.with(HashMap::from([(2, inner)]))),
            [
                "RootWebArea Shop ",
                "-button Buy disabled",
                "-Iframe  ",
                "---button Buy disabled"
            ]
        );
    }

    #[test]
    fn tags_stand_in_for_an_accessibility_tree() {
        let text =
            |words: &str| json!({"nodeName": "#text", "nodeValue": words, "backendNodeId": 9});
        let root = json!({"nodeName": "#document", "backendNodeId": 1, "children": [
            {"nodeName": "HEAD", "children": [text("not shown")]},
            {"nodeName": "BODY", "backendNodeId": 2, "children": [
                {"nodeName": "P", "children": [text("Total")]},
                {"nodeName": "BUTTON", "backendNodeId": 3, "attributes": ["disabled", ""],
                    "children": [text("  Pay "), {"nodeName": "B", "children": [text("now")]}]},
                {"nodeName": "INPUT", "backendNodeId": 4, "attributes": ["placeholder", "City", "value", "Busan"]},
            ]},
        ]});
        let tree = tagged(&root, "D");
        assert_eq!(
            outline(&tree.elements),
            [
                "StaticText Total ",
                "button Pay now disabled",
                "textbox City "
            ]
        );
        // The attribute is only what the field began with.
        assert_eq!(tree.elements[2].value, None);
        assert_eq!(tree.fields, [(2, 4)]);
    }

    #[test]
    fn documents_differ_even_where_ids_only_count_up() {
        let id = |loader: &str| {
            let answer = json!({"frameTree": {"frame": {"id": "F", "loaderId": loader}}});
            frames(&answer)[0].document.clone()
        };
        assert_ne!(id("LID-0000000001"), id("LID-0000000002"));
        assert_eq!(
            parse(&ElementId(format!("{}:12", id("A")))),
            Some(("A", 12))
        );
    }

    #[test]
    fn a_cut_counts_characters() {
        let mut words = "가나다".to_owned();
        assert_eq!(cut(&mut words, Some(1)), 2);
        assert_eq!(words, "가");
        assert_eq!(cut(&mut words, None), 0);
    }
}
