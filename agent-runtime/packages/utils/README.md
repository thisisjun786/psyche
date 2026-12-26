# @psyche-agent-runtime/utils

Shared utilities for [omp](https://github.com/can1357/oh-my-pi) packages. Zero ceremony, Bun-first.

## Notable modules

| Module                                                                                                             | Purpose                                                                                      |
| ------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------- |
| `logger`                                                                                                           | Centralized logger writing to `~/.omp/logs/` (`bun test`: temp dir), rotating, never stdout  |
| `prompt`                                                                                                           | Jinja-style prompt templating and formatting helpers                                         |
| `dirs`                                                                                                             | Path helpers for omp config directories (`~/.omp`, XDG-aware on Linux)                       |
| `stream`                                                                                                           | `readStream` / `readLines` helpers over `ReadableStream`                                     |
| `ptree` / `procmgr`                                                                                                | Process trees, `ChildProcess` wrapper, process lifecycle management                          |
| `postmortem`                                                                                                       | Cleanup callbacks on exit, signals, and fatal exceptions                                     |
| `which`                                                                                                            | `$which()` binary lookup with caching                                                        |
| `fetch-retry`                                                                                                      | `fetch` with retry/backoff policies                                                          |
| `fs-error`                                                                                                         | Errno guards (`isEnoent` and friends)                                                        |
| `env` / `worker-host`                                                                                              | Environment plumbing and side-effect-free worker-host entry contract (`workerHostEntry`)     |
| `abortable` / `async`                                                                                              | AbortSignal-aware stream/promise helpers                                                     |
| `peek-file`                                                                                                        | Read the first N bytes of a file with pooled buffers                                         |
| `frontmatter`, `glob`, `mime`, `temp`, `format`, `snowflake`, `tab-spacing`, `path-tree`, `sanitize-text`          | Smaller single-purpose helpers                                                               |

Import from the root barrel or per-module subpaths (`@psyche-agent-runtime/utils/<module>`).

## Install

```sh
bun add @psyche-agent-runtime/utils
```

Ships TypeScript source directly (no build step); requires Bun ≥ 1.4.4.

## References

- [Monorepo README](https://github.com/can1357/oh-my-pi#readme)
- [Upstream changelog](https://github.com/can1357/oh-my-pi/blob/e8c09171198f8efaff4aefd54c8ce892a529b742/packages/utils/CHANGELOG.md)
