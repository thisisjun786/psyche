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
        r#"Run a short JavaScript program that calls your other tools. You get back only what it prints or returns, so use it to make many calls in one step, to loop, or to filter large results before you read them. Call a tool directly when one call is enough.
`tools.call(name, args)` makes one call with that tool's usual arguments. `tools.parallel([{{tool, args}}, ...])` makes several: reads run together, changes run one by one in order. Every result is {{ok: true, text}} or {{ok: false, error}}. With `uncertain: true` the call may have taken effect, so check before you repeat it.
Example:
const files = ["a.md", "b.md"];
const pages = tools.parallel(files.map(path => ({{tool: "read", args: {{path}}}})));
return pages.map((page, i) => files[i] + ": " + (page.ok ? page.text.split("\n").length + " lines" : page.error)).join("\n");
`console.log` and `return` make the result, up to {} KiB. The program has no files, network, modules or timers of its own. It can make {MAX_CALLS} calls, and {MAX_CHANGES} to each tool that changes something. It cannot ask for approval, delegate or run another program."#,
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
