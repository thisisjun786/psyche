// SPDX-License-Identifier: AGPL-3.0-only
//! The real worker process, answered by a scripted host.
use psys_outlets::script::{
    MAX_BATCH, MAX_CODE, MAX_OUTPUT, ScriptCall, ScriptReply, ScriptStep, Scripts,
};
use psys_tools::code_mode::CodeMode;
use std::time::{Duration, Instant};

fn mode() -> CodeMode {
    CodeMode::new(env!("CARGO_BIN_EXE_psyche-worker").into())
}

fn echo(call: &ScriptCall) -> ScriptReply {
    ScriptReply {
        ok: call.tool != "broken",
        text: format!("{} {}", call.tool, call.args.0),
        uncertain: call.tool == "broken",
    }
}

/// The size of every batch and the end.
async fn drive(mode: &CodeMode, code: &str) -> (Vec<usize>, ScriptStep) {
    let mut script = mode.start(code).unwrap();
    let mut batches = Vec::new();
    let mut replies = Vec::new();
    loop {
        match script.next(replies).await {
            ScriptStep::Calls(calls) => {
                batches.push(calls.len());
                replies = calls.iter().map(echo).collect();
            }
            end => return (batches, end),
        }
    }
}

async fn output(code: &str) -> String {
    match drive(&mode(), code).await.1 {
        ScriptStep::Done { output } => output,
        other => panic!("{code}: {other:?}"),
    }
}

async fn failure(code: &str) -> (String, String) {
    match drive(&mode(), code).await.1 {
        ScriptStep::Failed { reason, output } => (reason, output),
        other => panic!("{code}: {other:?}"),
    }
}

#[tokio::test]
async fn a_script_batches_calls_and_returns_only_its_summary() {
    let code = r#"
        const one = tools.call("ls", {path: "."});
        const many = await tools.parallel(Array.from({length: 20}, (_, n) => ({tool: "read", args: {n}})));
        console.log("saw", many.length, one);
        return many.filter(r => r.text.endsWith('{"n":7}')).map(r => r.text);
    "#;
    let (batches, end) = drive(&mode(), code).await;
    assert_eq!(batches, [1, MAX_BATCH, 20 - MAX_BATCH]);
    let output =
        "saw 20 {\"ok\":true,\"text\":\"ls {\\\"path\\\":\\\".\\\"}\"}\n[\"read {\\\"n\\\":7}\"]";
    assert_eq!(
        end,
        ScriptStep::Done {
            output: output.into()
        }
    );
}

#[tokio::test]
async fn a_failed_call_is_data_and_says_whether_it_is_uncertain() {
    let text = output(r#"const r = tools.call("broken"); return [r.ok, r.error, r.uncertain];"#);
    assert_eq!(text.await, r#"[false,"broken {}",true]"#);
    let text = output(r#"return tools.call("read").uncertain"#);
    assert_eq!(text.await, "");
}

#[tokio::test]
async fn nothing_but_the_language_and_the_tools_is_in_reach() {
    let text = output(
        r#"const names = ["require", "process", "fetch", "XMLHttpRequest", "WebSocket", "Deno",
              "Bun", "std", "os", "setTimeout", "Worker", "scriptArgs", "print"];
           return names.filter(name => name in globalThis);"#,
    );
    assert_eq!(text.await, "[]");
    for module in ["fs", "std", "os", "/etc/hosts", "./x.js"] {
        let code = format!("const m = await import({module:?}); return Object.keys(m);");
        let (reason, _) = failure(&code).await;
        assert!(reason.contains("could not load module"), "{reason}");
    }
}

#[tokio::test]
async fn mistakes_name_their_line_and_keep_what_was_printed() {
    let (reason, printed) = failure("console.log('before');\nmissing.field;").await;
    assert_eq!(reason, "ReferenceError: missing is not defined (line 2)");
    assert_eq!(printed, "before");
    let (reason, _) = failure("return 1 +;").await;
    assert!(reason.starts_with("SyntaxError"), "{reason}");
    let (reason, _) = failure("await new Promise(() => {});").await;
    assert_eq!(reason, "it waited for a promise that nothing settles");
    let (reason, _) = failure("throw 'plain';").await;
    assert_eq!(reason, "plain");
    let (reason, _) = failure("tools.parallel({tool: 'read'})").await;
    assert!(reason.contains("array of {tool, args}"), "{reason}");
    let (reason, _) = failure("tools.call('read', 'a.txt')").await;
    assert!(reason.contains("must be an object"), "{reason}");
}

#[tokio::test]
async fn code_output_and_memory_are_bounded() {
    let (reason, _) = failure(&" ".repeat(MAX_CODE + 1)).await;
    assert!(reason.contains("longer than"), "{reason}");
    let (reason, _) =
        failure("const all = []; for (;;) all.push('x'.repeat(1e6) + all.length);").await;
    assert!(reason.contains("memory"), "{reason}");
    let (reason, _) = failure("const deep = () => deep(); deep();").await;
    assert!(reason.contains("stack"), "{reason}");
}

#[tokio::test]
async fn a_raw_dump_is_cut_on_a_character_and_says_what_to_return_instead() {
    assert_eq!(MAX_OUTPUT, 16 * 1024);
    // Three bytes a character. Each prefix moves the limit within one.
    for prefix in ["", "a", "ab"] {
        let code = format!("console.log('{prefix}' + '한'.repeat(20000)); return 'lost';");
        let text = output(&code).await;
        let (kept, notice) = text.split_once("\n[").unwrap();
        assert!(text.len() <= MAX_OUTPUT && text.len() > MAX_OUTPUT - 3);
        assert!(
            kept.strip_prefix(prefix)
                .unwrap()
                .chars()
                .all(|c| c == '한')
        );
        assert!(notice.contains("Filter or aggregate inside the program"));
        assert!(notice.ends_with("not raw tool output.]"), "{notice}");
    }
    let short = output("return 'x'.repeat(16000)").await;
    assert_eq!(short, "x".repeat(16000));
    // Throwing a tool result is no way around the limit.
    let (reason, _) = failure("throw new Error('한'.repeat(20000))").await;
    assert!(reason.starts_with("Error: 한") && reason.len() < 1100);
    assert!(reason.ends_with("error was cut.]"), "{reason}");
}

#[tokio::test]
async fn an_endless_loop_ends_and_waiting_for_a_tool_costs_no_time() {
    let brief = mode().with_time(Duration::from_millis(300));
    for code in [
        "while (true) {}",
        "for (;;) { try { while (true) {} } catch {} }",
        "const spin = async () => { for (;;) await null; }; await spin();",
        "/(a+)+$/.test('a'.repeat(40) + 'b')",
    ] {
        let started = Instant::now();
        let (_, end) = drive(&brief, code).await;
        let ScriptStep::Failed { reason, .. } = end else {
            panic!("{code}: {end:?}")
        };
        assert!(reason.contains("computing time"), "{code}: {reason}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }
    let mut script = brief.start("tools.call('slow'); return 'back'").unwrap();
    assert!(matches!(script.next(vec![]).await, ScriptStep::Calls(_)));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let reply = ScriptReply {
        ok: true,
        text: String::new(),
        uncertain: false,
    };
    let back = ScriptStep::Done {
        output: "back".into(),
    };
    assert_eq!(script.next(vec![reply]).await, back);
}

#[tokio::test]
async fn a_worker_that_does_not_answer_is_refused() {
    let mut other = CodeMode::new("/bin/true".into()).start("").unwrap();
    let ScriptStep::Failed { reason, .. } = other.next(vec![]).await else {
        panic!("another program is not the worker")
    };
    assert!(reason.contains("same version"), "{reason}");
    assert!(CodeMode::new("worker".into()).start("").is_err());
}

/// Children of this test process that still run or were never reaped.
#[cfg(target_os = "linux")]
fn workers(marker: &std::path::Path) -> usize {
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter(|entry| {
            let path = entry.path();
            let own = std::fs::read_to_string(path.join("status"))
                .is_ok_and(|status| status.contains(&format!("\nPPid:\t{}\n", std::process::id())));
            let zombie =
                std::fs::read_to_string(path.join("stat")).is_ok_and(|stat| stat.contains(") Z "));
            let same = std::fs::read(path.join("cmdline"))
                .is_ok_and(|line| line.starts_with(marker.as_os_str().as_encoded_bytes()));
            own && (zombie || same)
        })
        .count()
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropping_a_busy_script_leaves_no_process() {
    // Other tests of this file start the same program, so give this one a name.
    let dir = std::env::temp_dir().join(format!("code-mode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let own = dir.join("own-worker");
    std::fs::copy(env!("CARGO_BIN_EXE_psyche-worker"), &own).unwrap();
    let mode = CodeMode::new(own.clone());
    {
        let mut script = mode.start("while (true) {}").unwrap();
        let busy = tokio::time::timeout(Duration::from_millis(300), script.next(vec![]));
        assert!(busy.await.is_err());
        assert_eq!(workers(&own), 1);
    }
    assert_eq!(workers(&own), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

/// How a program ends that reads `count` files of `size` bytes together.
async fn read_large(count: usize, size: usize) -> ScriptStep {
    let code = format!(
        "const pages = tools.parallel(Array({count}).fill({{tool: 'read', args: {{}}}}));
        return pages.map(page => page.text.length).join();"
    );
    let mut script = mode().start(&code).unwrap();
    let ScriptStep::Calls(calls) = script.next(Vec::new()).await else {
        panic!("no calls");
    };
    let page = ScriptReply {
        ok: true,
        text: "line\n".repeat(size / 5),
        uncertain: false,
    };
    script.next(vec![page; calls.len()]).await
}

#[tokio::test]
async fn a_batch_of_large_results_arrives_whole_or_the_program_says_why() {
    let output = "6000000,6000000,6000000".into();
    assert_eq!(read_large(3, 6_000_000).await, ScriptStep::Done { output });
    let ScriptStep::Failed { reason, .. } = read_large(MAX_BATCH, 8_000_000).await else {
        panic!("more than the program's memory");
    };
    assert!(reason.contains("memory"), "{reason}");
}

#[tokio::test]
async fn large_arguments_go_in_smaller_groups_and_none_is_lost() {
    let code = r#"
        const page = "line\n".repeat(1_200_000);
        const writes = [1, 2, 3, 4].map(n => ({tool: "write", args: {path: `${n}`, content: page}}));
        const small = [5, 6].map(n => ({tool: "write", args: {path: `${n}`, content: ""}}));
        return tools.parallel([...writes, ...small]).map(r => JSON.parse(r.text.slice(6)).path).join();
    "#;
    let (batches, end) = drive(&mode(), code).await;
    assert_eq!(batches.iter().sum::<usize>(), 6);
    let output = "1,2,3,4,5,6".into();
    assert_eq!(end, ScriptStep::Done { output });

    let (reason, _) = failure("tools.call('write', {content: 'x'.repeat(20_000_000)})").await;
    assert!(
        reason.contains("arguments of write are too large"),
        "{reason}"
    );
}
