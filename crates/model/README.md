<!-- SPDX-License-Identifier: MIT -->
# psyche-model

This crate rebuilds model requests from a session journal, encodes them for
Anthropic Messages or OpenAI Responses, collects streamed replies and accounts
for usage. `Gateway` implements the [model Outlet](../outlets/src/model.rs).
Set `PSYCHE_GATEWAY=riya` to send Responses requests through
[RIYA](../../model-gateway/README.md) to a Chat Completions provider.
The default `external` mode sends Messages or Responses to a separate gateway.

## Gateway security

Use HTTPS for a gateway on another computer. External mode allows HTTP and sends
both the API key and the entire request unencrypted. RIYA accepts HTTP only on
loopback and takes an absolute `riya-file:` reference in `ICARUS_API_KEY`.
Only RIYA reads the provider key. Loopback addresses and
`localhost` bypass proxies. Other hosts follow system proxy settings, including
`NO_PROXY`. The client never follows redirects.

## Prepare a request

1. Pass the session key and ordered journal items to
   [`replay::replay`](src/replay.rs). It returns the format, request and most
   recent reset since the last receipt. Replay uses recorded instructions and
   notes without invoking Plugs. It removes notes from withdrawn sources and
   discards a summary if a source it summarizes was withdrawn.
2. Supply the installation's stable salt to [`wire::affinity`](src/wire.rs)
   to derive account affinity. Pass the resulting value to `Gateway::from_env`
   along with the format, an injected `Clock` and a measurement callback.
   Set `ICARUS_BASE_URL` (with or without a final `/v1`) and `ICARUS_API_KEY`.
   In external mode the Messages encoder puts affinity in request metadata.
   For Responses the transport carries affinity in headers.
   For RIYA, set `RIYA_ACCOUNT` to the public label for the selected key.
   RIYA keeps affinity local and authenticates with the provider key.
3. Use `wire::previous(items, run, request_number).cloned()` with
   `Gateway::with_previous` before `Model::wire`. Pass `None` on reset.
   The Messages encoder verifies the prior receipt against the unmarked
   prefix and retains its last eligible block beyond the 20-block lookup
   window. Use `wire::wire_after` for the same operation offline.
4. Send `Wire.bytes`. `Wire.plain` omits the encoder's cache markers.
   Between resets, `Wire::is_continued_by` checks that the next request
   preserves the previous bytes through the last complete message, including
   that message boundary. An identical retry can pass this check.

For a private run, `replay::private_request` builds a request from the run's
instructions, input and answer schema. It uses lane affinity. The optional
read-only lookups default to an empty list.

Withdrawal removes notes from the named source and invalidates summaries
that depend on it. Earlier assistant replies, signed reasoning, tool output
and human text remain as recorded. An answer may repeat a withdrawn fact.
Start a new session to avoid carrying those replies forward.

## Handle one attempt

[`collect`](src/lib.rs) passes each received piece to the caller's recording
callback. Only `Stop::Done` and `Stop::Calls` return the collected pieces
successfully. A stream that ends early or reports `CutOff` returns
`ModelError::Later`. An explicit `Stop::Refused` returns `ModelError::Refused`.
The transport should report `Refused` only when the provider would reject
the same request again. Connection, send and read failures default to `Later`.
An invalid address, a rejected certificate or a permanent access problem
returns `Fatal`. The decoders reject malformed tool arguments with `Later`
before releasing any calls. `collect` preserves errors from the transport.
Never dispatch calls from the recording callback.

`Gateway` emits a `Measurement` on completion, error or drop. Bind a
nonblocking callback per attempt with `with_observer`. Use `Measurement::receipt`
with the request and attempt numbers, wire, reset and previous wire and receipt.
Keep this receipt even when the attempt failed. A provider refusal before any
output sets `rejected`. Its reported counts remain available for diagnosis.
Count rejected attempts separately and omit them from token totals and cache
comparisons. For miss accounting, use the most recent non-rejected receipt.
A cancellation or broken stream alone does not mark an attempt rejected.
The caller schedules retries
on `Later` using the same wire and account, respecting `after_ms`. The HTTP
client never retries internally. A `Retry-After` delay above five minutes
is reduced to five minutes, whether given in seconds or as an HTTP date.

Five minutes of silence or two hours total ends the attempt. The event stream
allows up to 64 MiB including comments, 16 MiB per buffered event or line,
and 256 tool calls per answer. Exceeding a limit returns `Later` without
releasing calls or reporting a completed answer.

Copy `Measurement::retry_reason` before consuming the measurement for a
receipt. When the retry budget runs out, show the last attempt's reason.
These fixed messages distinguish name lookup, connection, gateway and answer
failures without exposing request data, credentials or the gateway address.

The Messages and Responses decoders use [`usage::Observations`](src/usage.rs) for each attempt.
Later counts replace earlier readings. Responses includes
cached tokens in its input count, so plain input requires both counts.
Missing counts stay unknown. Use `usage::receipt` with the attempt timings,
wire and normalized usage even when the stream was interrupted.
