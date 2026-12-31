// SPDX-License-Identifier: AGPL-3.0-only
//! The `run_code` tool. A script runs in a child session of its own, where the
//! program takes the place of a model. Its calls meet the same judgment,
//! journal and stop as any other call, and only its end reaches the parent.
use psys_outlets::script::{MAX_CALLS, MAX_CHANGES, MAX_CODE, MAX_OUTPUT};
use psys_types::{Json, Tool};
use serde::Deserialize;

/// The name of the tool that runs a script.
pub const CODE_TOOL: &str = "run_code";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    code: String,
}

/// The program, or what to fix in the call.
pub(crate) fn parse(args: &str) -> Result<String, String> {
    let code = serde_json::from_str::<Arguments>(args)
        .map_err(|_| r#"Pass the program as {"code": "..."}."#)?
        .code;
    if code.trim().is_empty() {
        return Err("The program is empty.".into());
    }
    if code.len() > MAX_CODE {
        return Err(format!("The program is longer than {MAX_CODE} bytes."));
    }
    Ok(code)
}

/// Include this definition in both the opening catalog and the root grant, and
/// set `Parts::scripts`.
pub fn code_tool() -> Tool {
    let about = format!(
        r#"Run a JavaScript program that batches, filters or joins many tool calls. Skip it when one call, such as `grep` or `shell`, can answer.
`tools.call(name, args)` makes one call, `tools.parallel([{{tool, args}}, ...])` several. Each gives {{ok: true, text}} or {{ok: false, error}}. With `uncertain: true` it may have taken effect, so check before repeating. `text` is a raw string: the file for `read`, one name per line for `ls`.
Unsure of a file or record's shape? Inspect one sample first. Never return whole files or full lists: filter and aggregate here, return only needed fields.
Example:
const paths = ["a.json", "b.json"];
return tools.parallel(paths.map(path => ({{tool: "read", args: {{path}}}})))
  .map((r, i) => [paths[i], r.ok ? JSON.parse(r.text).port : r.error]).filter(row => row[1] !== 80);
You see only what it returns or logs, up to {} KiB. No state is kept between `run_code` calls. Limits: {MAX_CALLS} calls, {MAX_CHANGES} per changing tool. No files, network, modules, timers or approval."#,
        MAX_OUTPUT / 1024,
    );
    Tool {
        name: CODE_TOOL.into(),
        about,
        schema: Json(
            serde_json::json!({
                "type": "object", "additionalProperties": false, "required": ["code"],
                "properties": {"code": {
                    "type": "string", "minLength": 1,
                    "description": "The body of an async JavaScript function."
                }}
            })
            .to_string(),
        ),
    }
}

#[test]
fn the_description_stays_short_and_warns_against_raw_dumps() {
    let about = code_tool().about;
    // Every request carries it. The version before these rules took 1,071 bytes.
    assert!(about.len() < 1_071, "{}", about.len());
    for rule in [
        "Skip it when one call, such as `grep` or `shell`, can answer",
        "Inspect one sample first",
        "Never return whole files or full lists",
        "No state is kept between `run_code` calls",
        "`text` is a raw string",
        "JSON.parse(r.text)",
        "up to 16 KiB",
    ] {
        assert!(about.contains(rule), "{rule}");
    }
}
