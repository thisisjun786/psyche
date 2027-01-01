// SPDX-License-Identifier: AGPL-3.0-only
//! External tool servers in the installed program. The server is a program on
//! this computer and the model's replies are scripted.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_types::Format;
use rpc::{Rpc, reply};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use support::Gateway;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../crates/tools/tests/fixtures/mcp_server.py"
);

fn call(id: &str, tool: &str, args: Value) -> String {
    reply(Format::Responses, Some((id, tool, args)))
}

fn paint(id: &str) -> String {
    let args = json!({"name":"pier__paint_boat","arguments":{"color":"red"}});
    call(id, "call_tool", args)
}

fn answer() -> String {
    reply(Format::Responses, None)
}

fn scene() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("work")).unwrap();
    fs::create_dir(root.path().join("home")).unwrap();
    root
}

/// The person's own list, next to their other settings.
fn connect(root: &Path) {
    let args = [FIXTURE.into(), root.join("log").display().to_string()];
    let pier = json!({"command":"python3","args":args,"about":"Work at the pier"});
    let file = json!({"servers":{"pier":pier}}).to_string();
    fs::write(root.join("home/mcp.json"), file).unwrap();
}

fn command(root: &Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .current_dir(root.join("work"))
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only");
    command
}

fn painted(root: &Path) -> usize {
    let log = fs::read_to_string(root.join("log")).unwrap_or_default();
    log.matches("tools/call").count()
}

fn names(request: &Value) -> Vec<&str> {
    let tools = request["tools"].as_array().unwrap().iter();
    tools.map(|tool| tool["name"].as_str().unwrap()).collect()
}

#[test]
fn a_connected_tool_is_found_and_asks_before_each_call() {
    let root = scene();
    connect(root.path());
    let gateway = Gateway::new(vec![
        call("find", "find_tools", json!({"query":"paint"})),
        paint("one"),
        answer(),
        paint("two"),
        answer(),
    ]);
    let args = ["rpc", "--session", "work", "--model", "fixture"];
    let mut rpc = Rpc::spawn(command(root.path(), &gateway).args(args));
    rpc.until("ready");
    for (id, allow) in [(1, false), (2, true)] {
        rpc.send(json!({"type":"prompt","id":id,"text":"Paint the boat."}));
        rpc.until("accepted");
        let asked = rpc.until("permission");
        assert_eq!(asked["tool"], "call_tool");
        assert!(asked["arguments"].to_string().contains("pier__paint_boat"));
        assert_eq!(painted(root.path()), 0);
        rpc.send(
            json!({"type":"decision","id":id + 10,"run":asked["run"],"act":asked["act"],
            "revision":asked["revision"],"permission":asked["permission"],"allow":allow}),
        );
        assert_eq!(rpc.until("decision")["taken"], true);
        rpc.until("done");
    }
    rpc.finish(0);
    assert_eq!(painted(root.path()), 1);

    let requests = gateway.requests();
    assert_eq!(requests.len(), 5);
    for request in &requests {
        assert_eq!(
            request["tools"].to_string(),
            requests[0]["tools"].to_string()
        );
        assert_eq!(request["instructions"], requests[0]["instructions"]);
    }
    assert!(names(&requests[0]).contains(&"find_tools"));
    assert!(!requests[0].to_string().contains("paint_boat"));
    assert!(requests[1].to_string().contains("pier__paint_boat"));
}

#[test]
fn one_command_can_allow_one_connected_tool_by_its_name() {
    for (allow, count) in [("pier__paint_boat", 1), ("pier__refuse", 0)] {
        let root = scene();
        connect(root.path());
        let gateway = Gateway::new(vec![paint("one"), answer()]);
        let args = [
            "run",
            "--model",
            "fixture",
            "--allow",
            allow,
            "Paint the boat.",
        ];
        let output = command(root.path(), &gateway).args(args).output().unwrap();
        let shown = String::from_utf8_lossy(&output.stderr);
        assert_eq!(painted(root.path()), count, "{shown}");
        assert_eq!(output.status.success(), count == 1, "{shown}");
    }
}

#[test]
fn an_ordinary_session_uses_a_connected_tool_without_a_question() {
    let root = scene();
    connect(root.path());
    let gateway = Gateway::new(vec![paint("one"), answer()]);
    let output = command(root.path(), &gateway)
        .env_remove("PSYCHE_APPROVALS")
        .args(["run", "--model", "fixture", "Paint the boat."])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(painted(root.path()), 1);
}

/// A program cannot ask the person, so only what they allowed or listed as
/// read-only runs. The rest never reaches the server.
#[test]
fn a_program_joins_connected_tools_without_new_permission() {
    let root = scene();
    let args = [
        FIXTURE.into(),
        root.path().join("log").display().to_string(),
    ];
    let pier = json!({"command":"python3","args":args,"read_only":["boats"]});
    let file = json!({"servers":{"pier":pier}}).to_string();
    fs::write(root.path().join("home/mcp.json"), file).unwrap();
    let code = r#"
        const external = (name, args) => tools.call("call_tool", {name, arguments: args});
        const found = await tools.call("find_tools", {names: ["pier__boats"]});
        const [boats, paint, refuse] = await Promise.all([
            external("pier__boats", {}),
            external("pier__paint_boat", {color: "red"}),
            external("pier__refuse", {}),
        ]);
        return [found.data.tools.length, boats.data.items[1].id, paint.text, refuse.code].join(" / ");
    "#;
    let gateway = Gateway::new(vec![
        call("program", "run_code", json!({ "code": code })),
        answer(),
    ]);
    let output = command(root.path(), &gateway)
        .env("PSYCHE_CODE_MODE", "on")
        .args(["run", "--model", "fixture"])
        .args(["--allow", "pier__paint_boat", "Look at the boats."])
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{shown}");
    let sent = gateway.requests()[1].to_string();
    let result = "1 / tern / Painted it red. / needs_approval";
    assert!(sent.contains(result), "{sent}");
    assert_eq!(painted(root.path()), 2);
}

#[test]
fn without_a_server_the_opening_has_no_extra_tool() {
    let root = scene();
    let gateway = Gateway::new(vec![answer()]);
    let args = ["run", "--model", "fixture", "Hello."];
    let output = command(root.path(), &gateway).args(args).output().unwrap();
    assert!(output.status.success());
    let requests = gateway.requests();
    let names = names(&requests[0]);
    assert!(
        !names
            .iter()
            .any(|name| name.ends_with("_tools") || *name == "call_tool" || name.contains("__"))
    );
}

#[test]
fn a_product_declares_servers_and_an_agent_can_leave_their_tools_out() {
    let root = scene();
    let product = root.path().join("product");
    fs::create_dir_all(product.join("agents")).unwrap();
    let log = root.path().join("log");
    let header = "format: unstable-1\nname: Harbor\nmade_for: 0.0.1-alpha.1\n";
    let servers = format!(
        "mcp_servers:\n  pier: {{command: python3, args: ['{FIXTURE}', '{}'], eager: true}}\n  \
         gone: {{command: no-such-program-anywhere, eager: true}}\n",
        log.display()
    );
    fs::write(product.join("product.yaml"), format!("{header}{servers}")).unwrap();
    for (tools, expected) in [
        ("", None),
        (
            "tools: [read, pier__refuse]",
            Some(["pier__refuse", "read"]),
        ),
    ] {
        fs::write(
            product.join("agents/mara.yaml"),
            format!("name: Mara\n{tools}\n"),
        )
        .unwrap();
        let gateway = Gateway::new(vec![answer()]);
        let output = command(root.path(), &gateway)
            .env("PSYCHE_PRODUCT", &product)
            .args(["run", "--model", "fixture", "Hello."])
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{shown}");
        // A server that is missing costs its own tools and nothing else.
        assert!(shown.contains("tool server gone: cannot start"), "{shown}");
        let requests = gateway.requests();
        let names = names(&requests[0]);
        match expected {
            Some(expected) => assert_eq!(names, expected),
            None => assert!(names.contains(&"pier__paint_boat") && names.contains(&"shell")),
        }
        assert!(!names.contains(&"find_tools"));
    }
}

#[test]
fn an_agent_can_name_a_tool_of_the_persons_own_server_as_the_server_does() {
    let root = scene();
    connect(root.path());
    let file = root.path().join("home/mcp.json");
    let mut own: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    own["servers"]["pier"]["eager"] = true.into();
    fs::write(&file, own.to_string()).unwrap();
    let product = root.path().join("product");
    fs::create_dir_all(product.join("agents")).unwrap();
    let header = "format: unstable-1\nname: Harbor\nmade_for: 0.0.1-alpha.1\n";
    fs::write(product.join("product.yaml"), header).unwrap();
    for (tool, starts) in [("pier__tide.lookup", true), ("quay__tide.lookup", false)] {
        let agent = format!("name: Mara\ntools: [read, {tool}]\n");
        fs::write(product.join("agents/mara.yaml"), agent).unwrap();
        let gateway = Gateway::new(vec![answer()]);
        let output = command(root.path(), &gateway)
            .env("PSYCHE_PRODUCT", &product)
            .args(["run", "--model", "fixture", "Hello."])
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), starts, "{shown}");
        if starts {
            let requests = gateway.requests();
            let names = names(&requests[0]);
            assert_eq!(names.len(), 2);
            assert!(names[0].starts_with("pier__tide_lookup_"), "{names:?}");
        } else {
            assert!(shown.contains("unknown tool"), "{shown}");
        }
    }
}

#[test]
fn a_list_that_cannot_be_read_is_named_before_a_session_exists() {
    let root = scene();
    let gateway = Gateway::new(vec![]);
    for (text, why) in [
        ("{", "mcp.json"),
        (r#"{"servers":{"pier":{}}}"#, "either a command or a url"),
        (
            r#"{"servers":{"pier":{"command":"a","env":["RIYA_API_KEY"]}}}"#,
            "private to this program",
        ),
    ] {
        fs::write(root.path().join("home/mcp.json"), text).unwrap();
        let args = ["run", "--model", "fixture", "Hello."];
        let output = command(root.path(), &gateway).args(args).output().unwrap();
        let shown = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success() && shown.contains(why), "{shown}");
    }
}
