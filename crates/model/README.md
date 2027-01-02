<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# psys-model

This crate sends model requests, collects streamed replies, counts the
usage of each session and answers judgments. [psys-outlets](../outlets/README.md)
holds the parts that need no provider: journal replay, encoding and usage.
Icarus uses only those and never this crate. `Gateway` implements the [model Outlet](../outlets/src/model.rs).
Set `PSYCHE_GATEWAY=RIYA` to send Responses requests through
[Rhea](../../model-gateway/README.md) to a Chat Completions provider.
The default `external` mode sends Messages or Responses to a separate gateway.

A host can also choose a connection itself with `Gateway::open_connection`.
It reads no environment settings. [`thinking`](../outlets/src/thinking.rs) describes the
thinking setting and which protocol can carry it. A chosen setting goes out as it
is, and the provider's refusal comes back as a readable error. Only a token budget
on direct Responses fails in the encoder, because that protocol has no field for it.

## Official subscriptions

`Gateway::open_subscription` answers on a sign-in of this computer.
[`Provider`](src/live/subscription.rs) names the subscriptions it can use. Claude
answers through the official `claude` command. ChatGPT answers
[over HTTP](#chatgpt-over-http), or through `codex app-server`. Grok answers
[through its client or over HTTP](#grok). [Antigravity](#antigravity) answers
through the official `agy acp`. Another client
implements the private `Harness` and `Resident` traits there. A connection of any
kind, including HTTP, can use the same [`Slots`](src/live/subscription/slots.rs):
it implements `Ask` and tells each `Slot` what it learned as a `Report`.

- **Sign-ins.** `SignIn` holds a public label and the client's own folder. Psyche
  asks the client who is signed in and never opens, copies or refreshes a
  credential. It refuses API key, console and cloud sign-ins. The client starts
  with a short list of environment variables, so no key or endpoint reaches it.
- **Tools.** The client's own tools are off. Psyche declares its tools on the
  client's pipes and only collects calls. Each call waits while the core checks,
  runs and records it, then receives the recorded result.
- **Conversation.** One running client serves later requests as long as they
  repeat what it knows byte for byte. After masking, shortening or any other change,
  a new client starts from the journal. At most four clients wait for a next request. The
  client of a finished background call gives way before that of any
  conversation. Dropping the `Gateway` ends every client and its helpers.
- **Choice.** A conversation keeps its sign-in while that one is open, also after
  reopening the session. A new one starts on `pin`, then follows `order`, then goes
  to the sign-in with the most room left. Within ten points of that, a weekly
  allowance that resets in the next 24 hours is used first. Without any reading,
  the configured order decides. The client reports the room left without a model
  request.
- **Thinking.** For Claude, off and a token budget travel as
  `MAX_THINKING_TOKENS`. Newer models can ignore both, which only a
  [probe](#verified-capabilities) shows. An effort that a client does not know
  goes to that client as well, and its refusal ends the request. The Claude client
  would silently change a budget under 1024 or not below the output limit, and the
  other clients have no setting for a budget, so those requests fail with the reason.
- **Payment.** Every kind of plan, extra usage, credits and the `[1m]` models are used
  as the account allows. Psyche turns no fast mode on or off for the Claude client.
- **Limits.** Psyche sends until the provider refuses. Use that was only read, also
  at 100%, helps to choose a sign-in and closes none. A provider's own statement that an
  account without paid usage has reached its limit counts as a refusal.
  `Report::RateLimit` closes a sign-in until its reset, also in later
  processes. If the provider limits only one model family, the others stay open.
  A limit on the whole account closes them all. `Report::AuthError` has no reset:
  the sign-in is tried last until it answers or the person signs in again. A
  request moves on only if nothing was answered yet. When every sign-in is closed
  it stops with a fixed text and the first reset time, which
  `subscription_diagnostic` recognizes.

`Subscription::cutoff` is the owner's own limit and `None` by default. With a
`Cutoff`, Psyche reads the use before a request and leaves an account that could
go on with paid usage at that percentage. A use that cannot be read stops nothing.

Two things stay outside Psyche's control. The client adds the signed-in email
address to each request to its own provider. If extra usage is enabled in the
account, the provider charges what goes past a limit. Only turning extra usage
off in the account settings rules that out.

### The `codex` client

[`codex`](src/live/subscription/codex.rs) speaks JSON-RPC with `codex app-server`.
Requests use the Responses format, so a journal can continue over HTTP.

- **Home.** Each client gets a private `CODEX_HOME` that is deleted with it. It holds
  Psyche's settings and a link to the sign-in's `auth.json`. The person's own
  settings, instructions, sessions and tool servers are not read or changed. The
  official client may refresh the sign-in through that link. A copy would sign
  the person's own client out, because a refresh token works once.
- **Tools and shortening.** Turning features off is not enough. The bundled model
  descriptions still offer a tool that edits files, and the client shortens a
  conversation near the model's limit. Psyche gives the client its own
  description of the one model in use, without either. If the client still
  reports a tool of its own, the request stops. If it reports shortening, the
  request returns `TooLong` and Psyche shortens the conversation itself.
- **A new client** gets the recorded conversation without encrypted reasoning,
  which belongs to the account that produced it.
- **Limits.** Plans that bill every request and accounts with credits work like any
  other. The client reports the allowance with its answers.

The client has no setting for the output limit, so `max_output` has no effect
here. It always asks for strict structured answers. A schema with optional fields
goes into the instructions instead.

### Grok

`Provider::Grok` drives the official [Grok CLI](https://github.com/xai-org/grok-build)
and works with an existing `grok login`. It shares the sign-ins, choice and
limits above and differs in these ways:

- **One run per request.** `grok -p` ends with its answer, but its session stays
  in the client's private folder. The next request resumes it and sends only what
  is new, so xAI can reuse the earlier part. If the client cannot continue it, a new
  session gets the whole conversation. The first run of a session also asks xAI for
  a title, which appears in no receipt. Resuming is tested with the real client
  1.0.122 against a local server, without an xAI account.
- **Tools.** The client runs with no tools. The run stops if it reports any. Psyche's
  tools travel as text, and calls come back as structured output that Psyche checks
  before release. With tools or a schema, text arrives when the answer is complete.
- **Limits.** A refusal names no reset, so Psyche then asks `grok agent stdio` for
  the account's usage and opens no session there. It asks the same way to choose
  between accounts and for a cutoff. Pay-as-you-go and prepaid credits stop nothing.
- **Isolation.** The client gets a private home folder, the path of the person's
  sign-in file and `GROK_DISABLE_API_KEY_AUTH=1`. It never sees `XAI_API_KEY` or
  the person's own configuration, which can name a paid key. Cancelling sends
  SIGTERM, then SIGKILL after three seconds, so a renewed sign-in can be saved.
  That happens in the background. A host calls [`settle`](src/live/subscription/unfinished.rs)
  before it exits, which also waits for a direct sign-in that is being renewed.

Delegating whole tasks to Grok's own agent is a separate job and not part of this
lane. That agent runs its tools itself, while here the core authorizes every
tool ([0005](../../docs/decisions/0005-psyche-proposes-core-commits.md)).

`Provider::GrokDirect` calls `https://api.x.ai/v1` without a client. The product
supplies its own [`OAuthClient`](src/live/subscription/grok/oauth.rs) with a client
ID that xAI issued to it. Psyche contains no client ID and refuses the CLI's.
`GrokSession` signs in with a browser and PKCE or with a device code. It keeps
each account in one file that only its owner can read and renews it under a lock
shared by all processes. A rejected bearer is renewed once before the account
counts as signed out. xAI documents no usage check for this route. It replaces
the refresh token on use. If its reply is lost, that account needs a new sign-in.

### Antigravity

[`Provider::Antigravity`](src/live/subscription/antigravity.rs) drives Google's official
client with `agy acp`, its documented Agent Client Protocol server. It works with an
existing `agy acp --login`. Psyche starts the unmodified program, never opens its
credential and contacts no Google address itself. You are responsible for checking
that your agreement with Google allows this use of the account.

- **No tools of its own.** Each client gets a private workspace with one custom agent:
  `tools: []` and `excludeDefaultComponents: true`, so the model reads only Psyche's
  instructions. The client silently uses its default agent if it cannot load
  that one. Psyche's agent therefore names a server on the bridge below, and a model
  that starts to answer before the client connected there is stopped. Psyche
  refuses every permission request for a tool that is not its own.
- **Psyche's tools** are an MCP server on loopback with a random bearer, loaded with
  `eagerMcpServers`. It only collects calls. The client runs the calls of an answer one
  by one, so each becomes an answer of its own and the later ones count no tokens. If the
  client stops waiting for a result, a new one starts from the journal.
- **Conversation.** Messages travel as a JSON document, so text such as `/compact` is
  never a command of the client. One client serves later requests as above.
- **Structured answers.** The protocol has no field for a schema. It goes into the
  instructions, and Psyche passes on only the JSON value of the answer.
- **Limits.** `/usage` calls no model. Psyche asks it after a refusal for quota, because
  the same words describe a busy server, to choose between accounts and for a cutoff.
  Gemini has its own limit beside the one for Claude and GPT models. An account that
  reports no limit works too. `useG1Credits` in the client's settings decides whether
  the client goes on with paid credits.
- **Thinking.** The level goes to the client as it was chosen. The client refuses one that
  the model does not offer, and so does Psyche's error.

The client offers no setting for the output limit, so `max_output` has no effect. It keeps
the conversations in its own history, and may ask for a title, which appears in no receipt.

Tests use scripted clients for [`claude`](tests/fixtures/claude_cli.py),
[`codex`](tests/fixtures/codex_cli.py), [`grok`](tests/fixtures/grok_cli.py) and
[`agy`](tests/fixtures/agy_cli.py), or a local server. They contact no provider.

### ChatGPT over HTTP

[`chatgpt`](src/live/subscription/chatgpt.rs) sends recorded Responses requests
straight to the provider and starts no other program. It uses the public OAuth
client of the official Codex CLI. Every request names `psyche` as its origin.
Choice, limits and stops are the ones described above.

| `SignIn` | Holds | Who renews it |
| --- | --- | --- |
| `managed: true` | Psyche's own sign-in from `Subscription::chatgpt_login` | Psyche, once per expiry across processes |
| `managed: false` | An existing Codex folder | Codex only. Psyche reads `auth.json` and never writes to the folder |

- **Sign-in.** `Login::browser` listens on loopback port 1455 or 1457.
  `Login::device` returns a code to enter in a browser on any computer. The
  stored file is readable only by its owner. Never copy it to another computer,
  because renewing one copy ends the other.
- **Completion.** A broken stream or a completion without an answer is
  retryable. Only a terminal answer releases calls. Missing token counts
  stay unknown and do not trigger another send of a valid answer.
- **Refused tokens.** After a 401 the request is sent once more with a renewed
  sign-in. If that fails, the slot reports `AuthError`.
- **Limits.** The provider's refusal closes a slot until the reset it names. An
  allowance of one model closes only that model. Psyche asks for the plan's usage only
  to choose between accounts and for a cutoff. With a cutoff, a full allowance that
  names no model closes the whole slot if credits could pay for it. No setting falls
  back to an API key, including one stored beside the Codex sign-in.
- **Output limit.** Every request sends `max_output` as `max_output_tokens`.
- **History.** Encrypted reasoning is recorded with a digest of its account and
  replayed only there. Another account receives the conversation without it.

Tests use local servers and contact no provider.

## Verified capabilities

A record shows what a model did with an option, not only what a provider or client
accepts. It is information for a person or a product and stops no request: an option
that is unverified or failed still goes out as it was chosen.
[`capability::Registry`](src/capability.rs) keeps one file per registered model
on this computer.

1. Describe the connection with `Gateway::route_key` and pass a `Registration`
   to `Registry::register`. The first call sends one short request per option
   through that `Gateway`, within its budget. `capability::standard` lists the
   usual options of a lane. Add the exact budgets, sizes and counts you use.
2. Read the `Record` to show or suggest options. `Record::allow` names the first
   one that is not proven as a typed `Refusal`, and `Record::offers` answers for one.
3. On every later start call `register` again. It sends nothing, even if the
   first probe failed or was interrupted. If another process is still running
   that probe, it waits for the result.

`register` compares the route with the one that was probed. If the client
version, endpoint, protocol or metadata differs, it stores the difference, calls
the registry's warning callback and returns a stale record. Calls continue on
the last verdicts. Only `Registry::reprobe` sends trials again, so call it when
the person asks. An option without a usable answer then keeps its last verdict,
unless the address or protocol changed. A verdict never moves to another address.

| Option | What proves it |
| --- | --- |
| Thinking off | No thinking block, a provider count of zero thinking tokens and no output tokens beyond the visible text. Without that count it fails as unmeasured |
| Effort, budget | Thinking arrived or was counted, and stayed within the budget. Without a count, the whole output has to fit in the budget. Two effort levels are not compared with each other |
| Tools, structured answer, image input | The expected call, JSON value or colors |
| Embed | Vectors of the requested size that place a paraphrase closer than another topic |
| Rerank | The right document first, and exactly as many as requested |
| Decision | A valid probability answer to a question with a known result |
| Image | The number and size in the returned files. Quality needs the provider's report |

`max_output` is a ceiling that every request carries, so it is not an option
here. Image trials read the returned pixels: an edit has to change the picture,
a mask has to protect its side and every reference has to show. To add another
implementation, provide [`Subject`](../outlets/src/capability.rs).

A record holds the lane, route kind, protocol, client version, model, your name
for it and the verdicts. An endpoint and the metadata appear only as SHA-256
digests. Someone who guesses an address can confirm it by its digest. Keys and
accounts are not stored. A name and its options are stored as the host wrote them,
so a local server's placeholder key such as `none` can also be a name or an effort.

## Show accounts and models

[`adapter::RiyaAdapter`](src/adapter.rs) answers a product's questions about its
connections. The product decides which model does which job and what a person
sees. One can pin its models and show nothing, and another can draw a settings
screen from the same [`Adapter`](../outlets/src/adapter.rs).

```rust,ignore
let mut adapter = RiyaAdapter::new(Some(registry));
adapter.add_key("example", "work", Some("RIYA_KEYCHAIN:work"))?;
adapter.add_subscription(subscription)?;
adapter.connect("example", registration, Arc::new(gateway))?;
```

| Call | Sends | Shows |
| --- | --- | --- |
| `accounts` | Nothing | Credential state, used allowance and reached limits |
| `check_account` | Nothing, but may open the system keychain | The same for one account |
| `models` | Nothing | Models of all lanes with proven options, options that are not proven and what went stale |
| `check` | One small request, which may be billed | Whether the connection answers |
| `reprobe` | One trial per option | The new result |

- `State::NotChecked` means that nobody has asked yet. `State::Ready` means that
  a key can be read or a sign-in has reported its allowance. The provider can
  still refuse it.
- `connect` does not probe. Call `Registry::register` as before. After a
  `reprobe`, call it again to get the new `Record`. That sends nothing.
- After a client update, call `connect` again with the new `route_key`. The entry
  then shows the change as stale.
- No value or error adds a key, token, folder or readable address. Model names and
  options stay as the host wrote them. `accounts` shows the label of a key as
  `[hidden 1]` if it contains that key.

## Gateway security

Use HTTPS for a gateway on another computer. External mode allows HTTP and sends
both the API key and the entire request unencrypted. Rhea accepts HTTP only on
loopback and takes an absolute `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference in
`ICARUS_API_KEY`. Without one it reads the keychain entry for `RIYA_ACCOUNT`.
Rhea alone sends the provider key. A host reads a keychain key through
`keychain::Entry` before it opens a session, only to redact it from error texts.
Loopback addresses and `localhost` bypass proxies. Other hosts follow system proxy settings, including
`NO_PROXY`. The client never follows redirects.

## Calls through a hub

`PSYCHE_GATEWAY=hub` sends requests to [`psys-model-relay`](../model-relay/README.md)
on another computer. A host can use [`HubConnection`](src/live/hub.rs) and
`Gateway::open_hub` instead of the environment. [`relay`](src/relay.rs) holds the
types that both sides share.

The worker encodes the request and the hub sends it, so the hub chooses neither
model nor wording. Every attempt has an ID. `End` is released only after the hub's
receipt arrived. If the stream breaks first, the worker asks for the receipt and then
stops the attempt. It reports `Later` only when the hub confirms that no answer had
begun. Everything else is `Fatal` with an unknown outcome, so nothing repeats it.

Hub requests take no proxy. Plain HTTP goes only to a private address or a
Tailscale name, and `RIYA_HUB_CA` adds a certificate authority for HTTPS.

## Prepare a request

`replay`, `wire`, `usage` and `thinking` below are modules of `psys-outlets`
behind its `requests` feature.

1. Pass the session key and ordered journal items to
   [`replay::replay`](../outlets/src/replay.rs). It returns the format, request and most
   recent reset since the last receipt. Replay uses recorded instructions and
   notes without invoking Plugs. It removes notes from withdrawn sources and
   discards a summary if a source it summarizes was withdrawn.
2. Supply the installation's stable salt to [`wire::affinity`](../outlets/src/wire.rs)
   to derive account affinity. Pass the resulting value to `Gateway::from_env`
   along with the format, an injected `Clock` and a measurement callback.
   Set `ICARUS_BASE_URL` (with or without a final `/v1`) and `ICARUS_API_KEY`.
   In external mode the Messages encoder puts affinity in request metadata.
   For Responses the transport carries affinity in headers.
   For Rhea, set `RIYA_ACCOUNT` to the public label for the selected key.
   Rhea keeps affinity local and authenticates with the provider key.
3. Use `replay::previous(items, run, request_number).cloned()` with
   `Gateway::with_previous` before `Model::wire`. Pass `None` on reset.
   The Messages encoder verifies the prior receipt against the unmarked
   prefix and retains its last eligible block beyond the 20-block lookup
   window. Use `wire::wire_after` for the same operation offline.
4. Send `Wire.bytes`. `Wire.plain` omits the encoder's cache markers.
   Between resets, `Wire::is_continued_by` checks that the next request
   preserves the previous bytes through the last complete message, including
   that message boundary. An identical retry can pass this check.

`Model::reads` names the file types the route of a model takes.
[`src/live/reading.rs`](src/live/reading.rs) lists a pair of route and type only
when the provider documents it or a test of the client covers it. Every other
pair counts as unsupported. The host fills in the Base64 of a file right before
`Model::wire`, so a receipt and a journal hold only its hash.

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
An HTTP error reply also records its status and the full `Retry-After` wait.
A throttle such as HTTP 429 sets `rejected` with zero counts. Other failures,
such as HTTP 503, a timeout or a broken stream, may have used tokens, so
counts they did not report stay unknown.
Count rejected attempts separately and omit them from token totals and cache
comparisons. For miss accounting, use the most recent non-rejected receipt.
`Model::diagnostic` turns an error into one of the fixed texts of this crate, or
`None`. A wrapper around a `Gateway` has to pass that call through.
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

The Messages and Responses decoders use [`usage::Observations`](../outlets/src/usage.rs) for each attempt.
Later counts replace earlier readings. Responses includes
cached tokens in its input count, so plain input requires both counts.
Missing counts stay unknown. Use `usage::receipt` with the attempt timings,
wire and normalized usage even when the stream was interrupted.

## Embed, rerank and image lanes

[`lanes`](src/lanes/mod.rs) reaches auxiliary models through the contracts in
[`psys-outlets`](../outlets/README.md). Open a `Route` with `Settings` (URL,
key, account label and model), then choose the provider's protocol.

| Lane | Type | Protocols |
| --- | --- | --- |
| Embed | `RemoteEmbed` | OpenAI and compatible, Cohere v2, Voyage, Jina, Gemini |
| Rerank | `RemoteRerank` | Cohere v2, Voyage |
| Image | `ImageGateway` | OpenAI Images, Black Forest Labs FLUX, Gemini Interactions |

Each lane follows the same rules.

- The key is a value, a `RIYA_FILE:` or a `RIYA_KEYCHAIN:` reference, read once.
  It is never forwarded to another host. Subscriptions serve text only.
- Every option goes out as it was chosen, whether a probe has tried it or not.
- The host's `Screen` can change or refuse each text. The runtime's screen passes
  text unchanged. No text is searched for the route's key, so a short local key
  such as `none` stops no ordinary text.
- `Route::metered` asks the budget before each send. Only a refusal or a failed
  connection counts as free. After a server fault or timeout the amount is
  unknown.
- Each send leaves one `LaneReceipt`, also if it is cancelled or its future is
  dropped. Unknown amounts stay unknown.
- One call makes one attempt. Nothing here retries, follows a redirect or
  selects another model.

### Embed and rerank

`Use::Stored` and `Use::Asked` become the provider's own words for documents and
questions. OpenAI has no such setting. The name of a vector space includes the
protocol, the model and a digest of the address, so moving to another server
needs a new index. `Embedding::similarity` refuses vectors of another name or
size. Recall drops matches by meaning below `Embed::floor`, which is a low 0.2
for every remote model. Set the measured one of your model with `with_floor`.
An answer from another model or of another size is an error. Vectors
arrive with length one. Texts the provider would cut silently are refused where
it can be told to do so.

A ranking has to name every requested document once. `RankJudge` in
[`psys-cognition`](../cognition/README.md) lets recall use any `Rerank`.
`Rerank::floor` is zero here, and recall drops what scores no higher.

### Images

One `ImageRequest` covers generation, edits, a mask, several references, size,
aspect, quality and count. An option the provider cannot express is an error
before sending.

`Mask` says which side may change. OpenAI edits transparent pixels and FLUX and
Gemini edit white ones, so the lane converts it. The mask has to match the size
of the first reference.

| Not supported | Why |
| --- | --- |
| Masks on FLUX before 3.1 and Gemini before Nano Banana 3 | These models take none. FLUX's separate fill model has another request |
| Exact size and quality on Gemini | It takes an aspect and a resolution class |

A picture is expensive, so an open request is stored through `Jobs` before it
is sent and stays open until the host calls `Images::close`. Store the pictures
first. `ImageResult::exact` says whether their number and size are as asked.
FLUX's job name and address are stored before the first question about
it. Only a refusal or a reported failure closes a request by itself. While it is
open, a second identical request returns `ImageError::Open` with its ticket.
`Images::resume`
fetches the result of a named job. If no job name arrived, the outcome is
`Uncertain`, and only the host can close it and buy again. FLUX files are
fetched only from its own hosts.
[`FileJobs`](src/lanes/jobs.rs) stores digests, job names and addresses in one
private file. It stores no prompt, picture or key.

## Voice

[`voice`](src/voice/mod.rs) reaches speech providers through the ports in
[`psys_outlets::voice`](../outlets/src/voice.rs). The host chooses the voice, the
manner and the moment to speak. A transcript is ordinary input and never an
approval.

| Type | Port | Provider | Key |
| --- | --- | --- | --- |
| `CoralSpeak` | `TextToSpeech` | CoralBricks `qwen3-tts-value`, in the Korean voice `Sohee` unless the host names another | `PSYCHE_KEY_CORALBRICKS_PAYG` |
| `CoralListen` | `SpeechToText`, no speakers | CoralBricks `qwen3-asr-1.7b-value`, or `cohere-transcribe-2.0-value` for more accuracy | `PSYCHE_KEY_CORALBRICKS_PAYG` |
| `SonioxListen` | `SpeechToText` with speakers | Soniox `stt-async-v6` | `PSYCHE_KEY_SONIOX` or `SONIOX_API_KEY` |
| `ElevenSpeak` | `TextToSpeech`, no instructions | ElevenLabs `eleven_multilingual_v2`. The host names the voice | `PSYCHE_KEY_ELEVENLABS` or `ELEVENLABS_API_KEY` |

- `open` takes a function that finds a key by name and returns `None` without a
  key. `new` takes the settings themselves. Neither sends anything.
- An option the provider cannot express is an error before sending, such as
  speakers from CoralBricks. So is a recording over 25 MiB or of an unknown type.
- Opus is asked for at 48 kHz, as messengers play it. A clip that does not start
  like the requested format is an error.
- One call makes one paid attempt. `VoiceError` tells a refused account, a
  limit with its wait, a fault of the provider and a timeout apart. After a
  timeout the provider may still charge.
- Soniox stores what it receives. The adapter deletes the recording and the
  transcript there after success, failure, timeout and cancellation. If the
  process ends first or every deletion fails, Soniox deletes them after 30 days.

`open` also looks up another address, such as one in another region:
`PSYCHE_CORALBRICKS_VOICE_URL`, `PSYCHE_SONIOX_URL` or `PSYCHE_ELEVENLABS_URL`.

These calls have no `LaneReceipt` and no budget yet. Psyche Core uses them in its
[Telegram gateway](../../apps/psyche-core/README.md#voice-messages).

## Dedicated judgments

[`judgment::JudgmentGateway`](src/judgment.rs) implements
[`JudgmentProvider`](../outlets/src/judgment.rs) for a decision model such as
Clef, Jev, Jev-Omni or pplx-decider-flash-v1.3. No writing model, writer
credentials or text parser participate. If the decision model fails, nothing
else is asked. Pass one shared gateway to the runtime across sessions.

Use `JudgmentGateway::new(endpoint, protocol, model, api_key, batch_cap,
supports_box)`. Alternatively, `JudgmentGateway::from_env()` returns `Ok(None)`
when every setting is absent. A partial or invalid configuration returns an
error without exposing the values.

| Setting | Meaning |
| --- | --- |
| `PSYCHE_JUDGMENT_URL` | Required full POST URL. HTTPS or loopback HTTP, without credentials, query or fragment. |
| `PSYCHE_JUDGMENT_MODEL` | Required model name. It has to match the scope exactly. |
| `PSYCHE_JUDGMENT_PROTOCOL` | `system-one` for `/v1/systemone` (default) or `openai-decisions` for `/v1/decisions`. |
| `PSYCHE_JUDGMENT_API_KEY` | Optional bearer key for this endpoint only, or a `RIYA_FILE:` or `RIYA_KEYCHAIN:` reference. |
| `PSYCHE_JUDGMENT_BATCH_CAP` | 1 to 128 questions per call, default 16. |
| `PSYCHE_JUDGMENT_WAIT_MS` | 1 to 60000 milliseconds per call, default 1200. |
| `PSYCHE_JUDGMENT_BOX` | `true` only when the System One model finds boxes. Default `false` lets the runtime omit just those questions. |

Each call sends one JSON POST with no redirects or retries. The host checks
scope and groups independent questions. Owner, visibility,
revision, reference time, deadline and confidence thresholds stay local.

| Primitive | System One | OpenAI Decisions |
| --- | --- | --- |
| `Noul` | `noul` | `predicate` |
| `Choice` | `choice` | `choice` |
| `Score` | `score` | `score` |
| `Box` | `box`, with pictures as assets | Not supported |

Put a text that several questions are about, such as a memory, in
`JudgmentQuestion::inputs`. A batch then sends it once, in the `state` or `input`
field in front of the questions, and each question names it. A text that only
one question has stays in that question.

Answers are matched by question name and option, never by position. The same
model has to answer every question once with the requested type. Prose, a
missing answer or an extra one invalidates the whole reply. A typed refusal
affects only its own question.

Providers round probabilities. Shares with two to five decimals may miss 1 by
the rounding of each share, so three times 0.33 is valid. More exact shares
have to sum to 1 within 0.00001. Expected values divide by the actual sum. The
answer keeps the provider's numbers, and the runtime applies its thresholds.

A reply without a known input and output count carries no usable counts. A known
charge survives invalid answers and HTTP errors. Missing amounts stay unknown.
`JudgmentGateway::reporting` adds a `LaneReceipt` for each send.

Each body is limited to 1 MiB. The earlier of the scope deadline and the wait
ends the attempt. Explicit cancellation stops the send without counting as
an outage. A failed call returns `ProviderError::Transient`. The third
consecutive failure and subsequent failures return `GatewayOutage` until a
valid reply resets the count. A timeout counts only when the scope left at
least the full wait. The same applies to dropping an in-flight send. If
the third send was dropped, the next call reports the outage before sending.

## Judgments without a dedicated judge

[`judgment::ModelJudge`](src/judgment/channel.rs) implements the same
`JudgmentProvider` over any `Model`, such as the `Gateway` that also writes. A
product without `PSYCHE_JUDGMENT_URL` then needs no second connection. It sends
one request per batch with a strict JSON schema and accepts only values that fit
it. Prose, a missing answer or an unknown option gets one more try and then
counts as no answer. The second try does not repeat the rejected answer, and
each further send first checks that the sources still stand. It cannot judge boxes.

What a writing model calls 0.8 is no calibrated probability. Every `JudgmentResponse` therefore
carries its `Provenance`: `Dedicated`, `Text` for a `ModelJudge`, or `StandIn` for a writing model
that took the place of a dedicated judge in a `FailoverJudge`. A question sets its `min_confidence`
for the judge it was meant for, so an answer of a `StandIn` has to lie halfway between that and
certainty: 0.85 instead of 0.7. A product whose only judge is a `ModelJudge` keeps its own thresholds.

A model takes seconds and costs a full request, so ask it only rare questions
that nobody waits for. `ModelJudge::opening` asks for a model per batch, so a host
can record receipts for each one. It allows 60 seconds per send. Meter the `Gateway` with
the budget and leave `JudgmentRunner::with_budget` unset, or each send counts
twice. A closed budget arrives as `ProviderError::BudgetDeferred`. It never
reports `GatewayOutage`.

## OpenGateway

[`lanes::OpenGateway`](src/lanes/opengateway.rs) is an `Embed` for
`sionic-ai/comsat-embed-ko-8b-preview`. It needs no probe record, because it only
offers the two sizes that the service takes, 2,048 and 4,096. The default is
2,048. It takes half the room, and pgvector can index it as `halfvec`, which ends
at 4,000. A question gets the prefix that the
[publisher requires](https://huggingface.co/sionic-ai/comsat-embed-ko-8b-preview#usage).
The model reads 8,192 tokens, so only the first 8,000 bytes of a text are sent. One
request holds up to 64 texts and 128 KiB.

`OpenGateway::ready` tells a host whether the service answers, before it binds an
index. Every failure is an error at once, and clones then send nothing until the
pause ends. The adapter never answers with vectors of another model. What replaces
it is the host's choice, described in its
[README](../../apps/psyche-core/README.md#opengateway).

## Stencil Cloud

An OMP Pass opens [`stencil::Cloud`](src/stencil.rs), an optional accessory.
`Cloud::from_env()` returns `Ok(None)` without a key, and a host that never
opens one sends nothing there. Clones of one `Cloud` share its pauses and known
answers, so keep one for all sessions. Psyche Core opens it as its
[README](../../apps/psyche-core/README.md#omp-pass) says.

| Setting | Meaning |
| --- | --- |
| `STENCIL_API_KEY` | The key, or a `RIYA_FILE:` or `RIYA_KEYCHAIN:` reference |
| `STENCIL_CLOUD_URL` | Another server, with or without a final `/v1` |
| `STENCIL_SPOTLIGHT_URL` | Another full address for Spotlight only |

`Cloud::judge(usual)` wraps the product's own judge in a
[`FailoverJudge`](src/judgment/failover.rs). Jev answers what fits its 32K
tokens and picture sizes, and Gemini Decision 2 answers the rest. A timeout or
server fault gets two more tries. After that, or at once after a refusal, the
usual judge answers. The service then rests for as long as it asks. The judge
never reports `GatewayOutage`, so losing it stops no session. A cancelled or
withdrawn question goes to nobody else. One batch can take
several sends, so give the budget to `FailoverJudge::metered` and to the usual
judge (`JudgmentGateway::metered`, or the `Gateway` of a `ModelJudge`). Leave
`JudgmentRunner::with_budget` unset, because it admits a batch only once.
After a reply with `stencil-billed-to: exempt`,
further sends leave the budget alone until a reply says otherwise. The pass pays, so a reply without a price adds tokens and
calls but no unknown cost.

`FailoverJudge` keeps the last 256 answered batches of its `Cloud` in memory. It
holds a hash of each and the numbers of the answer. The same questions of the
same owner in the same visibility scope are then not sent again.
`FailoverJudge::batch_judge` asks up to 32 independent questions in each request.
It never asks the usual judge, so its caller falls back in its own way.

`Cloud::spotlight` opens [`Spotlight`](src/lanes/spotlight.rs), which implements
[`Relevance`](../outlets/src/relevance.rs). It makes one attempt of five seconds
on at most 1 MiB. Any failure means no scores, and the reader keeps every line.

Pass a `stencil::Notice` for each session to `Spotlight::noticing` and
`FailoverJudge::noticing`. It hears once if the service refused its key, its plan or its
allowance, also if an earlier session of the process met the refusal. A timeout or a
short pause is no refusal.

`Cloud::chat` opens an ordinary `Gateway` over Chat Completions for the three
`CHAT_MODELS`. The core decides what answers after a failure. A wait of more than five
minutes after a 429 is a used up allowance. It ends the call with a `Diagnostic` that
names the time, and nothing retries.

[Web search](../tools/README.md#web-lookups) has its own connection.

## CoralBricks

[`coralbricks::Coral`](src/coralbricks.rs) holds one key for two tiers. Keep one `Coral`
for all sessions, because its clones share what they learned about an outage.

`Coral::chat` opens an ordinary `Gateway` over Chat Completions for the `MODELS`. Thinking off
goes out as `reasoning_effort: none`, a thinking budget is refused, and no request
has a `store` field. Each request, also one to `Coral::flex`, carries a
`prompt_cache_key`, so that those with the same opening reach the same cache. Allow at least `PATIENCE`, 180 seconds, for one send to `VALUE`, which waits up to
two minutes for a place.

| Answer | Result | `Coral::resting` |
| --- | --- | --- |
| 429 `concurrency_limit` | `Later` after the named wait, or 2 seconds | no |
| 503 `overloaded` | `Later` | 5 minutes |
| 429 `insufficient_credits`, or any 402 | `Fatal` with a `Diagnostic` | 10 minutes |

`Coral::flex` opens [`Flex`](src/coralbricks/flex.rs), which implements
[`Delayed`](../outlets/src/delayed.rs) for work that can take hours. `submit` returns a `Ticket`.
Record it first, then `look` until the progress `ended`. `cancel` asks the
service to stop, and `forget` deletes the work and its answer. If `submit` ends with
`Unknown`, the work may run, so do not send it again by yourself. The service keeps
answers for 30 days. Both tiers are tested against a local server only.
