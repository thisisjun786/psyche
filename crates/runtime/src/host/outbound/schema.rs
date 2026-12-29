// SPDX-License-Identifier: AGPL-3.0-only
//! Inspect a separate view of JSON Schema. The adapter gets the original bytes.
use super::{Privacy, blocked};
use psyche_types::{Json, ModelError};
use serde_json::{Value, json};

impl Privacy<'_> {
    pub(super) fn schema(&self, schema: &Json) -> Result<(), ModelError> {
        let mut view: Value = serde_json::from_str(&schema.0).map_err(|_| blocked())?;
        // A duplicate could hide a default or example in the parsed view.
        // Check every original name and decoded string before detaching names.
        if self.strings(&schema.0)? != key_count(&view) {
            return Err(blocked());
        }
        self.literals(schema)?;
        declarations(&mut view, None);
        let text = view.to_string();
        (psyche_record::mask_input(&text, self.0) == text)
            .then_some(())
            .ok_or_else(blocked)
    }
}

fn key_count(value: &Value) -> usize {
    match value {
        Value::Object(map) => map.len() + map.values().map(key_count).sum::<usize>(),
        Value::Array(items) => items.iter().map(key_count).sum(),
        _ => 0,
    }
}

// A property name labels its instance values, never its type or description.
// Only follow schema keywords. Even an object named "properties" inside an
// example is ordinary data and must keep its field labels.
fn declarations(schema: &mut Value, field: Option<&str>) {
    let Value::Object(map) = schema else {
        label(schema, field);
        return;
    };
    for (keyword, value) in map {
        match keyword.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas" => {
                if let Value::Object(entries) = value {
                    let mut children = Vec::with_capacity(entries.len());
                    for (name, mut child) in std::mem::take(entries) {
                        declarations(&mut child, Some(&name));
                        children.push(child);
                    }
                    *value = Value::Array(children);
                } else {
                    label(value, field);
                }
            }
            "allOf" | "anyOf" | "oneOf" | "prefixItems" | "items" => {
                if let Value::Array(children) = value {
                    for child in children {
                        declarations(child, field);
                    }
                } else {
                    declarations(value, field);
                }
            }
            "additionalItems"
            | "contains"
            | "not"
            | "if"
            | "then"
            | "else"
            | "additionalProperties"
            | "unevaluatedProperties"
            | "unevaluatedItems"
            | "propertyNames"
            | "contentSchema" => declarations(value, field),
            "$schema" | "$ref" | "$id" | "$anchor" | "$dynamicRef" | "$dynamicAnchor"
            | "$comment" | "title" | "description" | "type" | "format" | "pattern" | "required"
            | "readOnly" | "writeOnly" | "deprecated" | "minimum" | "maximum" | "multipleOf"
            | "exclusiveMinimum" | "exclusiveMaximum" | "minLength" | "maxLength" | "minItems"
            | "maxItems" | "minProperties" | "maxProperties" | "minContains" | "maxContains"
            | "uniqueItems" | "contentEncoding" | "contentMediaType" => {}
            // Defaults, examples, enum members, constants and unknown extensions
            // can carry actual values. Apply the declared field name to them.
            _ => label(value, field),
        }
    }
}

fn label(value: &mut Value, field: Option<&str>) {
    if let Some(name) = field {
        *value = json!({(name): value.take()});
    }
}
