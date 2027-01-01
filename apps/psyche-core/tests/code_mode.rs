// SPDX-License-Identifier: AGPL-3.0-only
//! Programs of the model in the installed program, with real tools and the
//! real worker. Only the model provider is scripted.
#[path = "stop_work/rpc.rs"]
#[expect(dead_code)]
mod rpc;
mod support;

use psys_mock_gateway::{MockGateway, Request, lanes};
use psys_types::Format;
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};
use support::Gateway;

fn scene() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    fs::create_dir(&work).unwrap();
    for n in 0..6 {
        let level = if n == 4 { "high tide" } else { "low tide" };
        fs::write(work.join(format!("log{n}")), format!("{level}\n")).unwrap();
    }
    root
}

fn command(root: &Path, gateway: &Gateway) -> Command {
    let mut command = support::binary();
    command
        .env_remove("PSYCHE_PRESET")
        .env_remove("PSYCHE_APPROVALS")
        .current_dir(root.join("work"))
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("PSYCHE_HOME", root.join("home"))
        .env("PSYCHE_ENGINES", "none")
        .env("PSYCHE_FORMAT", "openai-responses")
        .env("ICARUS_BASE_URL", gateway.base_url())
        .env("ICARUS_API_KEY", "fixture-only")
        .args(["run", "--session", "work", "--model", "fixture"]);
    command
}

/// One turn whose first answer runs `code`. The requests, with the last one
/// holding the program's result.
fn turn(root: &Path, code: &str, change: impl FnOnce(&mut Command)) -> Vec<Value> {
    let call = ("call", "run_code", json!({ "code": code }));
    let replies = vec![
        rpc::reply(Format::Responses, Some(call)),
        rpc::reply(Format::Responses, None),
    ];
    let gateway = Gateway::new(replies);
    let mut command = command(root, &gateway);
    change(&mut command);
    let out = command.arg("Check the logs.").output().unwrap();
    let requests = gateway.requests();
    // The status also tells whether a tool was refused.
    assert_eq!(requests.len(), 2, "{out:?}");
    requests
}

fn on(command: &mut Command) {
    command.env("PSYCHE_CODE_MODE", "on");
}

fn result(requests: &[Value]) -> String {
    let last = requests[1]["input"].as_array().unwrap().last().unwrap();
    assert_eq!(last["type"], "function_call_output");
    last["output"].to_string()
}

fn offered(request: &Value) -> bool {
    let tools = request["tools"].as_array().unwrap();
    tools.iter().any(|tool| tool["name"] == "run_code")
}

#[test]
fn a_program_reads_many_files_and_changes_one() {
    let root = scene();
    let requests = turn(
        root.path(),
        r#"
        const logs = [0, 1, 2, 3, 4, 5].map(n => "log" + n);
        const read = tools.parallel(logs.map(path => ({tool: "read", args: {path}})));
        const high = logs.filter((_, n) => read[n].ok && read[n].text.includes("high"));
        const made = tools.call("write", {path: "report", content: high.join()});
        return {read: read.length, high, made: made.ok};
        "#,
        on,
    );
    assert!(offered(&requests[0]));
    let text = result(&requests);
    assert!(text.contains("log4") && !text.contains("log3"), "{text}");
    assert!(!requests[1].to_string().contains("low tide"));
    let report = fs::read_to_string(root.path().join("work/report"));
    assert_eq!(report.unwrap(), "log4");
}

#[test]
fn a_program_gets_the_ordinary_page_even_if_it_says_what_a_read_is_about() {
    let root = scene();
    let log: String = (1..=4000).map(|n| format!("step {n} went on\n")).collect();
    fs::write(root.path().join("work/long"), log).unwrap();
    let pass =
        MockGateway::answering(|request: &Request| lanes::stencil(request, |_, _| None, |_| 1.0));
    let code = r#"
        const plain = tools.call("read", {path: "long"}).text;
        const about = tools.call("read", {path: "long", about: "step 3000"}).text;
        return {same: plain === about, next: about.endsWith("[next offset: 2001]")};
    "#;
    let requests = turn(root.path(), code, |command| {
        on(command);
        command
            .env("STENCIL_API_KEY", "stencil-pass-0001")
            .env("STENCIL_CLOUD_URL", pass.base_url());
    });
    let text = result(&requests);
    assert!(
        !text.contains("false") && text.matches("true").count() == 2,
        "{text}"
    );
    let asked = pass.requests();
    assert!(asked.iter().all(|request| request.path != "/v1/spotlight"));
}

#[test]
fn a_program_cannot_do_what_needs_the_person() {
    let root = scene();
    let write = r#"
        const made = tools.call("write", {path: "report", content: "x"});
        return "read " + tools.call("read", {path: "log4"}).ok + ", " + made.error;
    "#;
    let requests = turn(root.path(), write, |command| {
        on(command);
        command.env("PSYCHE_APPROVALS", "every");
    });
    let text = result(&requests);
    assert!(text.contains("read true, Permission denied."), "{text}");
    assert!(text.contains("Make it directly."), "{text}");
    assert!(!root.path().join("work/report").exists());
}

#[test]
fn it_is_off_by_default_and_a_session_keeps_what_it_opened_with() {
    let code = "return tools.call('read', {path: 'log4'}).text;";
    let root = scene();
    let requests = turn(root.path(), code, |_| {});
    assert!(!offered(&requests[0]));
    assert!(!requests[1].to_string().contains("high tide"));
    // The tools of a session never change, so its cache stays good.
    assert!(!offered(&turn(root.path(), code, on)[0]));

    let root = scene();
    turn(root.path(), code, on);
    let requests = turn(root.path(), code, |_| {});
    assert!(offered(&requests[0]) && result(&requests).contains("high tide"));
    let requests = turn(root.path(), code, |command| {
        command.env("PSYCHE_CODE_MODE", "off");
    });
    assert!(offered(&requests[0]) && !result(&requests).contains("high tide"));
}

#[test]
fn a_product_can_turn_it_on_for_its_agents() {
    let root = scene();
    let product = root.path().join("product");
    fs::create_dir_all(product.join("agents")).unwrap();
    let version = env!("CARGO_PKG_VERSION");
    fs::write(
        product.join("product.yaml"),
        format!("format: unstable-1\nname: harbor\nmade_for: {version}\nfeatures: [code_mode]\n"),
    )
    .unwrap();
    fs::write(
        product.join("agents/mara.yaml"),
        "name: Mara\ntools: [read]\n",
    )
    .unwrap();
    let requests = turn(
        root.path(),
        "return tools.call('read', {path: 'log4'}).text + tools.call('ls', {path: '.'}).error;",
        |command| {
            command.env("PSYCHE_PRODUCT", &product);
        },
    );
    assert!(offered(&requests[0]));
    let text = result(&requests);
    assert!(text.contains("high tide"), "{text}");
    assert!(text.contains("can use these tools: read."), "{text}");
}
