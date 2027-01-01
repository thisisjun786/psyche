// SPDX-License-Identifier: AGPL-3.0-only
//! The real worker process, answered by a scripted host.
use psys_outlets::script::{
    Fault, MAX_BATCH, MAX_CODE, MAX_OUTPUT, ScriptCall, ScriptReply, ScriptStep, Scripts,
    StoreChanges, Stored,
};
use psys_tools::code_mode::CodeMode;
use psys_types::Json;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn mode() -> CodeMode {
    CodeMode::new(env!("CARGO_BIN_EXE_psyche-worker").into())
}

fn echo(call: &ScriptCall) -> ScriptReply {
    ScriptReply {
        ok: call.tool != "broken",
        text: format!("{} {}", call.tool, call.args.0),
        uncertain: call.tool == "broken",
        ..ScriptReply::default()
    }
}

fn done(output: &str) -> ScriptStep {
    ScriptStep::Done {
        output: output.into(),
        store: StoreChanges::default(),
    }
}

/// The size of every batch and the end.
async fn drive(mode: &CodeMode, code: &str) -> (Vec<usize>, ScriptStep) {
    let mut script = mode.start(code, Stored::new()).unwrap();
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
        ScriptStep::Done { output, .. } => output,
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
    assert_eq!(end, done(output));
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
        let code = format!("console.log('{prefix}' + '한'.repeat(20000)); return 'kept';");
        let text = output(&code).await;
        assert!(text.len() <= MAX_OUTPUT && text.len() > MAX_OUTPUT - 6);
        // What it returns matters more than what it printed.
        let text = text.strip_suffix("\nkept").unwrap();
        let (kept, notice) = text.split_once("\n[").unwrap();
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

/// What a program returns in place of `code`, which is too large.
async fn overflow(code: &str) -> Value {
    let text = output(code).await;
    assert!(text.len() <= MAX_OUTPUT, "{}", text.len());
    let value: Value = serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"));
    assert_eq!(value["truncated"], true);
    assert!(value["hint"].as_str().unwrap().contains("Filter or select"));
    value
}

#[tokio::test]
async fn a_large_value_becomes_a_whole_summary_with_sample_rows() {
    let rows = "Array.from({length: 3000}, (_, id) => ({id, name: '한글 이름 ' + id, tags: ['a'], ...(id % 2 && {next: null})}))";
    let row = json!({"id": 0, "name": "한글 이름 0", "tags": ["a"]});
    // The same for a list, and for its JSON as text.
    for code in [
        format!("return {rows}"),
        format!("return JSON.stringify({rows})"),
    ] {
        let list = overflow(&code).await;
        assert_eq!(
            (&list["type"], &list["item_count"]),
            (&json!("array"), &json!(3000))
        );
        assert!(list["total_bytes"].as_u64().unwrap() > 100_000);
        let keys = json!({"id": "number", "name": "string", "tags": "array(1)", "next": "null"});
        assert_eq!(list["keys"], keys);
        assert_eq!(list["sample"].as_array().unwrap().len(), 3);
        assert_eq!(list["sample"][0], row);
        assert_eq!(list["sample_shortened"], Value::Null);
    }
    let page = overflow(&format!("return {{total: 3000, rows: {rows}, next: 'b'}}")).await;
    assert_eq!(page["item_count"], 3);
    assert_eq!(
        page["keys"],
        json!({"total": "number", "rows": "array(3000)", "next": "string"})
    );
    assert_eq!(
        (&page["sample"]["total"], &page["sample"]["next"]),
        (&json!(3000), &json!("b"))
    );
    assert_eq!(page["sample"]["rows"][0], row);
    assert_eq!(page["sample_shortened"], true);
}

#[tokio::test]
async fn rows_and_text_too_large_for_a_sample_are_shortened_on_a_character() {
    for prefix in ["", "a", "ab"] {
        let text = format!("'{prefix}' + '한'.repeat(20000)");
        let rows = overflow(&format!("return Array(5).fill({{id: 7, body: {text}}})")).await;
        assert_eq!(
            (&rows["item_count"], &rows["sample_shortened"]),
            (&json!(5), &json!(true))
        );
        assert_eq!(rows["sample"][0]["id"], 7);
        let whole = |text: &str| {
            let text = text
                .strip_prefix(prefix)
                .unwrap()
                .strip_suffix('…')
                .unwrap();
            !text.is_empty() && text.chars().all(|c| c == '한')
        };
        assert!(whole(rows["sample"][0]["body"].as_str().unwrap()), "{rows}");
        let one = overflow(&format!("return {text}")).await;
        assert_eq!(one["total_bytes"], 60_000 + prefix.len());
        assert!(whole(one["sample"].as_str().unwrap()));
    }
    // Odd shapes still end in one whole summary.
    for code in [
        "return Object.fromEntries(Array.from({length: 9000}, (_, n) => ['key' + n, n]))",
        "return Array(300).fill('x'.repeat(100))",
        "return [Object.fromEntries(Array.from({length: 900}, (_, n) => ['한'.repeat(200) + n, n]))]",
        "let deep = 'x'.repeat(20000); for (let n = 0; n < 500; n++) deep = [deep]; return deep",
        "return '\\ud800'.repeat(20000)",
    ] {
        assert!(overflow(code).await["total_bytes"].as_u64().unwrap() > 16_000);
    }
    // Printed text leaves it at least half of the room.
    let text = output("console.log('p'.repeat(20000)); return Array(9000).fill({id: 1})").await;
    let (printed, value) = text.rsplit_once('\n').unwrap();
    assert!(text.len() <= MAX_OUTPUT && printed.len() > MAX_OUTPUT / 2);
    let value: Value = serde_json::from_str(value).unwrap();
    assert_eq!(value["item_count"], 9000);
    // A small value beside a long print stays whole.
    let text = output("console.log('p'.repeat(20000)); return Array(900).fill(7)").await;
    let value = text.rsplit_once('\n').unwrap().1;
    assert_eq!(serde_json::from_str::<Vec<u8>>(value).unwrap().len(), 900);
}

#[tokio::test]
async fn calls_that_are_awaited_together_are_sent_together() {
    let read = "async n => (await tools.call('read', {n})).text";
    for (code, expected) in [
        (format!("return (await Promise.all([1, 2, 3].map({read}))).length"), vec![3]),
        (format!("return (await Promise.all(Array(20).fill(1).map({read}))).length"), vec![16, 4]),
        // One wave after another.
        (format!("const two = async n => {{ await ({read})(n); return ({read})(n); }};
            return (await Promise.all([1, 2].map(two))).length"), vec![2, 2]),
        // One at a time, with or without `await`.
        ("for (const n of [1, 2]) await tools.call('read', {n});".into(), vec![1, 1]),
        ("const a = tools.call('read').ok; return a && tools.call('read').ok;".into(), vec![1, 1]),
        // A forgotten call still runs, and so does what follows it.
        ("tools.call('write'); [1, 2].forEach(async () => { await tools.call('a'); await tools.call('b'); });".into(), vec![3, 2]),
    ] {
        let (batches, end) = drive(&mode(), &code).await;
        assert!(matches!(end, ScriptStep::Done { .. }), "{code}: {end:?}");
        assert_eq!(batches, expected, "{code}");
    }
    let code = r#"
        const [good, bad] = await Promise.all([tools.call("read", {}), tools.call("broken", {})]);
        const late = tools.call("read", {});
        const {ok, text} = late;
        return [good, bad.ok, ok, text, {...late}, "text" in late, await late.then(r => r.ok)];
    "#;
    assert_eq!(
        output(code).await,
        r#"[{"ok":true,"text":"read {}"},false,true,"read {}",{"ok":true,"text":"read {}"},true,true]"#
    );
}

/// The end of a program whose one call gets this reply.
async fn answered(code: &str, reply: ScriptReply) -> ScriptStep {
    let mut script = mode().start(code, Stored::new()).unwrap();
    assert!(matches!(script.next(vec![]).await, ScriptStep::Calls(_)));
    script.next(vec![reply]).await
}

#[tokio::test]
async fn structured_output_arrives_as_data_and_a_failure_says_what_to_do() {
    let data = |text: &str, json: &str| ScriptReply {
        ok: true,
        text: text.into(),
        data: Some(Json(json.into())),
        ..ScriptReply::default()
    };
    let look = "const r = await tools.call('crm__list'); return [r.data?.items[0].id, r.text, r];";
    let end = answered(look, data("One.", r#"{"items":[{"id":"가"}]}"#)).await;
    let both = r#"["가","One.",{"ok":true,"data":{"items":[{"id":"가"}]},"text":"One."}]"#;
    assert_eq!(end, done(both));
    // Data that is its own text is there under both names and shows once.
    let end = answered(look, data("", r#"{"items":[{"id":"b"}]}"#)).await;
    let once = r#"["b","{\"items\":[{\"id\":\"b\"}]}",{"ok":true,"data":{"items":[{"id":"b"}]}}]"#;
    assert_eq!(end, done(once));
    // Plain text is never guessed to be data.
    let plain = ScriptReply {
        ok: true,
        text: r#"{"items":[]}"#.into(),
        ..ScriptReply::default()
    };
    let end = answered("return 'data' in tools.call('shell')", plain).await;
    assert_eq!(end, done("false"));

    let failed = ScriptReply {
        text: "한".repeat(2000),
        fault: Some(Fault {
            code: "invalid_arguments".into(),
            next_step: "Fix them.".into(),
            expected_signature: Some("crm__list(a: {cursor?: string})".into()),
            ..Fault::default()
        }),
        ..ScriptReply::default()
    };
    let fields = "const {error, ...rest} = await tools.call('crm__list'); return rest";
    let told = r#"{"ok":false,"code":"invalid_arguments","retryable":false,"effect_started":"unknown","next_step":"Fix them.","expected_signature":"crm__list(a: {cursor?: string})"}"#;
    assert_eq!(answered(fields, failed.clone()).await, done(told));
    // Thrown as it is, the part to act on comes before the cut.
    let thrown = answered("throw await tools.call('crm__list')", failed).await;
    let ScriptStep::Failed { reason, .. } = thrown else {
        panic!("{thrown:?}")
    };
    assert!(
        reason.starts_with(told.strip_suffix('}').unwrap()),
        "{reason}"
    );
    assert!(reason.len() < 1100, "{}", reason.len());
}

#[tokio::test]
async fn a_program_keeps_values_for_the_next_one_within_limits() {
    let kept: Stored = [("old", "[1]"), ("gone", "2"), ("name", "\"가\"")]
        .map(|(key, value)| (key.into(), value.into()))
        .into();
    let code = r#"
        store.set("new", {a: [store.get("old")[0], null]});
        store.set("old", "changed");
        const had = [store.delete("gone"), store.delete("never"), store.get("gone") ?? "none"];
        return [had, store.get("old"), store.get("new").a[0], tools.call("read").ok];
    "#;
    let mut script = mode().start(code, kept.clone()).unwrap();
    script.next(vec![]).await;
    let end = script.next(vec![ScriptReply::default()]).await;
    let set = [
        ("gone", None),
        ("never", None),
        ("new", Some(r#"{"a":[1,null]}"#)),
        ("old", Some("\"changed\"")),
    ]
    .map(|(key, value)| (key.to_owned(), value.map(str::to_owned)))
    .into();
    let read = vec!["old".into(), "gone".into()];
    let expected = r#"[[true,false,"none"],"changed",1,false]"#.into();
    let store = StoreChanges { set, read };
    assert_eq!(
        end,
        ScriptStep::Done {
            output: expected,
            store
        }
    );

    let mut script = mode().start("return store.keys()", kept).unwrap();
    let ScriptStep::Done {
        output: keys,
        store,
    } = script.next(vec![]).await
    else {
        panic!("no end")
    };
    assert_eq!(keys, r#"["gone","name","old"]"#);
    assert_eq!((store.read.len(), store.set.len()), (3, 0));

    for (code, cause) in [
        ("store.set('', 1)", "1 to 128 bytes"),
        ("store.set('한'.repeat(43), 1)", "1 to 128 bytes"),
        ("store.set('f', () => 1)", "only JSON values"),
        ("store.set('big', 'x'.repeat(16383))", "up to 16384"),
        (
            "for (let n = 0; ; n++) store.set('k' + n, 'x'.repeat(16000))",
            "full at 262144",
        ),
    ] {
        let (reason, _) = failure(code).await;
        assert!(reason.contains(cause), "{code}: {reason}");
    }
    let most = "store.set('한'.repeat(42), 'x'.repeat(16382))";
    assert_eq!(output(most).await, "");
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
    let mut script = brief
        .start("tools.call('slow'); return 'back'", Stored::new())
        .unwrap();
    assert!(matches!(script.next(vec![]).await, ScriptStep::Calls(_)));
    tokio::time::sleep(Duration::from_millis(600)).await;
    let reply = ScriptReply {
        ok: true,
        text: String::new(),
        ..ScriptReply::default()
    };
    let back = done("back");
    assert_eq!(script.next(vec![reply]).await, back);
}

#[tokio::test]
async fn a_worker_that_does_not_answer_is_refused() {
    let mut other = CodeMode::new("/usr/bin/true".into())
        .start("", Stored::new())
        .unwrap();
    let ScriptStep::Failed { reason, .. } = other.next(vec![]).await else {
        panic!("another program is not the worker")
    };
    assert!(reason.contains("same version"), "{reason}");
    assert!(
        CodeMode::new("worker".into())
            .start("", Stored::new())
            .is_err()
    );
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
        let mut script = mode.start("while (true) {}", Stored::new()).unwrap();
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
    let mut script = mode().start(&code, Stored::new()).unwrap();
    let ScriptStep::Calls(calls) = script.next(Vec::new()).await else {
        panic!("no calls");
    };
    let page = ScriptReply {
        ok: true,
        text: "line\n".repeat(size / 5),
        ..ScriptReply::default()
    };
    script.next(vec![page; calls.len()]).await
}

#[tokio::test]
async fn a_batch_of_large_results_arrives_whole_or_the_program_says_why() {
    let output = "6000000,6000000,6000000";
    assert_eq!(read_large(3, 6_000_000).await, done(output));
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
    let output = "1,2,3,4,5,6";
    assert_eq!(end, done(output));

    let (reason, _) = failure("tools.call('write', {content: 'x'.repeat(20_000_000)})").await;
    assert!(
        reason.contains("arguments of write are too large"),
        "{reason}"
    );
}
