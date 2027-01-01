# psys-connector-runner

Runs a connector: a program for a messenger, a recorder or a pair of glasses that
the owner installed and named by its path. Tethys and Theia share it
([0013](../../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#plugins-from-outside-run-beside-psyche)).
It downloads nothing, installs nothing and looks nothing up in `PATH`.

```rust,no_run
use psys_connector_runner::Connector;

# async fn example(folder: &std::path::Path) -> Result<(), psys_connector_runner::Error> {
let connector = Connector::new("/opt/connectors/discord")?
    .args(["--guild", "harbor"])
    .pass_env(["HOME", "DISCORD_TOKEN"]);
let reply = connector.call("read", &serde_json::json!({"cursor": null}), folder).await?;
println!("{} items", reply.items.len());
# Ok(())
# }
```

One call is one run of the program.

- It starts in the folder of the caller and in a process group of its own. It sees
  only the variables that `pass_env` lists, so list `PATH` or `HOME` if it needs them.
- It has to finish its work before it writes its last line. The group is killed
  right after, and also when the time is up, when it writes too much and when the
  caller stops waiting. A child that moved to another group is out of reach.
- `stderr` is thrown away. A connector that wants a log writes its own file.

## The lines, version 1

The program reads one line from standard input:

```json
{"v":1,"call":"read","input":{"cursor":null}}
```

It writes any number of items and then one last line, `done` or `error`:

```json
{"v":1,"item":{"text":"hello"}}
{"v":1,"done":{"cursor":"42"}}
```

What `call`, `input`, `item` and `done` hold is up to the caller, for example
[`psys-ingest`](../ingest/README.md#a-connector-program). A call that fails hands on
no items, so a connector sends them again next time.

| Code | Meaning |
| --- | --- |
| `sign_in`, `rate_limited`, `unavailable`, `unsupported`, `failed` | The connector reported it as `{"v":1,"error":"rate_limited"}` |
| `start` | There is no program at this path, or it cannot run |
| `timed_out`, `too_large` | It went over its `Limits`: 120 seconds and 64 MiB by default |
| `protocol` | A line that is not one of the above |
| `ended` | It stopped before its last line |

The list is fixed, and an error never quotes the program.

```sh
cargo test --locked -p psys-connector-runner
```
