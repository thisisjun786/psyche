// SPDX-License-Identifier: AGPL-3.0-only
//! Write a JSON schema the way a program would declare it, such as
//! `crm__list(a: {cursor?: string}): {items: {id: string}[]}`. It costs a model a
//! fraction of the schema. Whatever does not fit becomes `unknown`.
use serde_json::{Map, Value};
use std::fmt::Write as _;

/// How deep a shape is written out at most.
const DEPTH: usize = 5;
const UNKNOWN: &str = "unknown";
/// Choices of one value that are listed by name.
const CHOICES: usize = 12;

/// The name and arguments of a tool, in at most `room` bytes beside the name.
#[must_use]
pub fn call(name: &str, input: &Value, room: usize) -> String {
    let empty = |key| {
        input
            .get(key)
            .and_then(Value::as_object)
            .is_none_or(Map::is_empty)
    };
    if empty("properties") && names(input.get("required")).is_empty() && !composed(input) {
        return format!("{name}()");
    }
    format!("{name}(a: {})", shape(input, room))
}

fn composed(schema: &Value) -> bool {
    ["$ref", "anyOf", "oneOf", "allOf"]
        .iter()
        .any(|key| schema.get(key).is_some())
}

/// The shape of a value in at most `room` bytes.
#[must_use]
pub fn shape(schema: &Value, room: usize) -> String {
    let room = room.max(UNKNOWN.len());
    for (depth, all) in (1..=DEPTH)
        .rev()
        .map(|depth| (depth, true))
        .chain([(1, false)])
    {
        let mut writer = Writer {
            root: schema,
            text: String::new(),
            room,
            all,
        };
        if writer.write(schema, depth).is_some() {
            return writer.text;
        }
    }
    UNKNOWN.into()
}

struct Writer<'a> {
    root: &'a Value,
    text: String,
    room: usize,
    /// Name every field, and not only those that are required.
    all: bool,
}

impl<'a> Writer<'a> {
    /// `None` once the text has no room left.
    fn push(&mut self, text: &str) -> Option<()> {
        self.text.push_str(text);
        (self.text.len() <= self.room).then_some(())
    }

    fn write(&mut self, schema: &'a Value, depth: usize) -> Option<()> {
        let Some(fields) = schema.as_object() else {
            return self.push(UNKNOWN);
        };
        if let Some(path) = fields.get("$ref").and_then(Value::as_str) {
            // Only a part of the same schema. A loop ends with the depth.
            let target = path
                .strip_prefix('#')
                .and_then(|path| self.root.pointer(path));
            return match target {
                Some(target) if depth > 0 => self.write(target, depth - 1),
                _ => self.push(UNKNOWN),
            };
        }
        if let Some(value) = fields.get("const") {
            return self.push(&value.to_string());
        }
        if let Some(values) = fields.get("enum").and_then(Value::as_array)
            && !values.is_empty()
            && values.len() <= CHOICES
        {
            let values: Vec<_> = values.iter().map(Value::to_string).collect();
            return self.push(&values.join(" | "));
        }
        let choices = ["anyOf", "oneOf"]
            .iter()
            .find_map(|key| fields.get(*key)?.as_array());
        if let Some(choices) = choices.filter(|choices| !choices.is_empty()) {
            if depth == 0 {
                return self.push(UNKNOWN);
            }
            return self.union(choices.iter(), |writer, choice| {
                writer.write(choice, depth - 1)
            });
        }
        // Several parts at once have no short form that is always right.
        match fields
            .get("allOf")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
        {
            Some([only]) if !fields.contains_key("properties") => return self.write(only, depth),
            Some(_) if !fields.contains_key("properties") => return self.push(UNKNOWN),
            _ => {}
        }
        match fields.get("type") {
            Some(Value::Array(kinds)) if !kinds.is_empty() => self
                .union(kinds.iter(), |writer, kind| {
                    writer.kind(kind.as_str(), fields, depth)
                }),
            kind => self.kind(kind.and_then(Value::as_str), fields, depth),
        }
    }

    fn union<T>(
        &mut self,
        parts: impl Iterator<Item = T>,
        mut write: impl FnMut(&mut Self, T) -> Option<()>,
    ) -> Option<()> {
        for (index, part) in parts.enumerate() {
            if index > 0 {
                self.push(" | ")?;
            }
            write(self, part)?;
        }
        Some(())
    }

    fn kind(
        &mut self,
        kind: Option<&str>,
        fields: &'a Map<String, Value>,
        depth: usize,
    ) -> Option<()> {
        match kind {
            Some("integer" | "number") => self.push("number"),
            Some(kind @ ("string" | "boolean" | "null")) => self.push(kind),
            _ if depth == 0 => self.push(UNKNOWN),
            Some("array") => {
                let start = self.text.len();
                match fields.get("items") {
                    Some(items) => self.write(items, depth - 1)?,
                    None => self.push(UNKNOWN)?,
                }
                if self.text[start..].contains(" | ") {
                    self.text.insert(start, '(');
                    self.push(")")?;
                }
                self.push("[]")
            }
            Some("object") => self.object(fields, depth),
            None if fields.contains_key("properties") => self.object(fields, depth),
            _ => self.push(UNKNOWN),
        }
    }

    fn object(&mut self, fields: &'a Map<String, Value>, depth: usize) -> Option<()> {
        let none = Map::new();
        let named = fields.get("properties").and_then(Value::as_object);
        let required = names(fields.get("required"));
        if named.unwrap_or(&none).is_empty() {
            return match fields.get("additionalProperties") {
                Some(rest @ Value::Object(_)) => {
                    self.push("{[key: string]: ")?;
                    self.write(rest, depth - 1)?;
                    self.push("}")
                }
                _ => self.push("{[key: string]: unknown}"),
            };
        }
        let named = named?;
        let (mut first, mut rest): (Vec<_>, Vec<_>) = named
            .iter()
            .partition(|(name, _)| required.contains(&name.as_str()));
        // The order in a map depends on how the JSON library was built.
        first.sort_by_key(|(name, _)| *name);
        rest.sort_by_key(|(name, _)| *name);
        let hidden = !self.all && !rest.is_empty();
        if self.all {
            first.extend(rest);
        }
        self.push("{")?;
        for (index, (name, schema)) in first.iter().enumerate() {
            if index > 0 {
                self.push(", ")?;
            }
            let plain = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
            if name.chars().all(plain) && !name.starts_with(|c: char| c.is_ascii_digit()) {
                self.push(name)?;
            } else {
                self.push(&Value::from(name.as_str()).to_string())?;
            }
            let mark = if required.contains(&name.as_str()) {
                ": "
            } else {
                "?: "
            };
            self.push(mark)?;
            self.write(schema, depth - 1)?;
        }
        if hidden {
            let space = if first.is_empty() { "" } else { ", " };
            let mut more = String::new();
            let _ = write!(
                more,
                "{space}[{} more optional]: unknown",
                named.len() - first.len()
            );
            self.push(&more)?;
        }
        self.push("}")
    }
}

fn names(list: Option<&Value>) -> Vec<&str> {
    let list = list.and_then(Value::as_array).into_iter().flatten();
    list.filter_map(Value::as_str).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_schema_reads_like_a_declaration() {
        let input = json!({"type":"object","properties":{"cursor":{"type":"string"}},"required":["cursor"]});
        assert_eq!(
            call("crm__list", &input, 500),
            "crm__list(a: {cursor: string})"
        );
        let input = json!({"type":"object","properties":{"cursor":{"type":"string"}}});
        assert_eq!(
            call("crm__list", &input, 500),
            "crm__list(a: {cursor?: string})"
        );
        assert_eq!(call("now", &json!({"type":"object"}), 500), "now()");
        let output = json!({"type":"object","required":["items"],"properties":{
            "next":{"type":"string"},
            "items":{"type":"array","items":{"$ref":"#/$defs/item"}}},
            "$defs":{"item":{"type":"object","required":["id","total"],"properties":{
                "id":{"type":"string"},"total":{"type":"integer"}}}}});
        assert_eq!(
            shape(&output, 500),
            "{items: {id: string, total: number}[], next?: string}"
        );
    }

    #[test]
    fn choices_unions_and_odd_names_are_kept() {
        let odd = json!({"type":"object","properties":{
            "sort-by":{"enum":["name","age"]},
            "tags":{"type":"array","items":{"type":["string","null"]}},
            "extra":{"type":"object","additionalProperties":{"type":"number"}},
            "either":{"anyOf":[{"type":"string"},{"type":"boolean"}]},
            "any":{},"all":true}});
        assert_eq!(
            shape(&odd, 500),
            r#"{all?: unknown, any?: unknown, either?: string | boolean, extra?: {[key: string]: number}, "sort-by"?: "name" | "age", tags?: (string | null)[]}"#
        );
    }

    #[test]
    fn what_does_not_fit_becomes_unknown_and_a_loop_ends() {
        let inner: Map<_, _> = (0..40)
            .map(|n| (format!("field_{n}"), json!({"type":"string"})))
            .collect();
        let big = json!({"type":"object","required":["row"],
            "properties":{"row":{"type":"object","properties":inner},"note":{"type":"string"}}});
        assert_eq!(shape(&big, 200), "{row: unknown, note?: string}");
        let mut wide = json!({"type":"object","properties":inner});
        assert_eq!(shape(&wide, 200), "{[40 more optional]: unknown}");
        wide["required"] = json!(["field_3"]);
        assert_eq!(
            shape(&wide, 200),
            "{field_3: string, [39 more optional]: unknown}"
        );
        assert_eq!(shape(&wide, 10), "unknown");
        let tree = json!({"type":"object","properties":{"next":{"$ref":"#"}}});
        assert!(
            shape(&tree, 500).contains("{next?: {next?: unknown}"),
            "{}",
            shape(&tree, 500)
        );
        for room in 0..400 {
            for schema in [&big, &wide, &tree] {
                assert!(shape(schema, room).len() <= room.max(7));
            }
        }
    }
}
