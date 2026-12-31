// SPDX-License-Identifier: AGPL-3.0-only
//! The `run_code` tool. A script runs in a child session of its own, where the
//! program takes the place of a model. Its calls meet the same judgment,
//! journal and stop as any other call, and only its end reaches the parent.
use psys_outlets::script::{MAX_CALLS, MAX_CHANGES, MAX_CODE, MAX_OUTPUT};
use psys_types::{CALL_TOOL, Json, Tool, structured::FIND_TOOL};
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
/// set `Parts::scripts`. `external` says whether programs also get external
/// tools, which they look up like the model does.
pub fn code_tool(external: bool) -> Tool {
    let mut about = format!(
        r#"Run a JavaScript program that batches, filters or joins many tool calls. Skip it when one call, such as `grep` or `shell`, can answer.
`await tools.call(name, args)` makes one call. Reads run together under `Promise.all`, or `tools.parallel([{{tool, args}}, ...])`, which returns all results in order. Each gives {{ok: true, text, data?}} or {{ok: false, error, code, retryable, effect_started, next_step, expected_signature?}}. With `uncertain: true` it may have taken effect, so check before repeating. `text` is a raw string: the file for `read`, one name per line for `ls`. `data` is there only if the tool returns structured output, already parsed.
Unsure of a file or record's shape? Read one sample first, or if you already read them all, `store.set` what you need instead of reading again. Never return whole files or full lists: filter and aggregate here, return only needed fields.
Example:
const paths = ["a.json", "b.json"];
const files = await Promise.all(paths.map(path => tools.call("read", {{path}})));
return files.map((r, i) => [paths[i], r.ok ? JSON.parse(r.text).port : r.error]).filter(row => row[1] !== 80);
You see only what it returns or logs, up to {} KiB. For a later program, `store.set(key, json)`, `get`, `keys` and `delete` keep small values if this one succeeds. They can be gone, so be ready to make them again. Limits: {MAX_CALLS} calls, {MAX_CHANGES} per changing tool. No files, network, modules, timers or approval."#,
        MAX_OUTPUT / 1024,
    );
    if external {
        about.push_str(&format!(
            r#"
External tools: `tools.call("{FIND_TOOL}", {{names}})` gives their signatures in `data.tools`, and `tools.call("{CALL_TOOL}", {{name, arguments}})` calls one."#
        ));
    }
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
    let about = code_tool(false).about;
    // Every request carries it.
    assert!(about.len() < 1_800, "{}", about.len());
    assert!(!about.contains(CALL_TOOL));
    let external = code_tool(true).about;
    assert!(external.starts_with(&about) && external.len() < about.len() + 200);
    for rule in [
        "Skip it when one call, such as `grep` or `shell`, can answer",
        "Read one sample first",
        "`store.set` what you need instead of reading again",
        "Never return whole files or full lists",
        "keep small values if this one succeeds",
        "`text` is a raw string",
        "JSON.parse(r.text)",
        "up to 16 KiB",
    ] {
        assert!(about.contains(rule), "{rule}");
    }
}
