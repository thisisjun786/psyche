<!-- SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0 -->
# psyche-model

This crate rebuilds model requests from a session journal, encodes them for
Anthropic Messages or OpenAI Responses, collects streamed replies and accounts
for usage. The host supplies the [transport](../outlets/src/model.rs).

## Prepare a request

1. Pass the session key and ordered journal items to
   [`replay::replay`](src/replay.rs). It returns the format, request and most
   recent reset since the last receipt. Replay uses recorded instructions and
   notes without invoking plugs. It removes notes from withdrawn sources and
   discards a summary if a source it summarizes was withdrawn.
2. Supply the installation's stable salt to [`wire::affinity`](src/wire.rs)
   to derive account affinity. Pass the resulting value to `wire::wire`.
   Messages includes it in request metadata. For Responses the transport
   carries it in headers.
3. Send `Wire.bytes`. `Wire.plain` omits the encoder's cache markers.
   Between resets, `Wire::is_continued_by` checks that the next request
   preserves the previous bytes through the last complete message, including
   that message boundary. An identical retry can pass this check.

For a private run, `replay::private_request` builds a request from the run's
instructions, input and answer schema. It uses lane affinity and sets the
tool list to empty.

## Handle one attempt

[`collect`](src/lib.rs) passes each received piece to the caller's recording
callback. Only `Stop::Done` and `Stop::Calls` return the collected pieces
successfully. A stream that ends early or reports `CutOff` returns
`ModelError::Later`. Never dispatch calls from the recording callback.

Feed each provider usage object to a fresh [`usage::Observations`](src/usage.rs)
for that attempt. Later counts replace earlier readings. Responses includes
cached tokens in its input count, so plain input requires both counts.
Missing counts stay unknown. Use `usage::receipt` with the attempt timings,
wire and normalized usage even when the stream was interrupted.
