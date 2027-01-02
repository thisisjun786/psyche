<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Rhea

Rhea, called RIYA until [Brand v1.2](../docs/decisions/0013-twelve-modules-three-axes-four-layers.md#the-names), is Psyche’s built-in model gateway.
Settings, key references and addresses keep the old name.
It runs inside [`psys-model`](../crates/model/README.md) at the model Outlet used by Icarus.
The core selects a model, endpoint and account. Rhea sends one request
to that endpoint with the selected account's key. It never follows redirects,
selects an alternative or retries on its own. Only the core decides whether
to try again or stop.

Beside text it serves four auxiliary lanes: embed, rerank, decision and image.
A product connects them in code through
[the lane types](../crates/model/README.md#embed-rerank-and-image-lanes). Psyche
Core has a setting only for the
[decision lane](../crates/model/README.md#dedicated-judgments).

## Choose a route

Set `PSYCHE_GATEWAY=RIYA` for an OpenAI-compatible Chat Completions provider.
Store the provider key in the system keychain under a nonsecret account label.
The label also appears in receipts. The key determines which account is billed.

```sh
psyche key set research             # type the key, or pipe it on standard input
export PSYCHE_GATEWAY=RIYA
export PSYCHE_FORMAT=openai-responses
export ICARUS_BASE_URL=https://api.experientiallabs.ai/v1
export RIYA_ACCOUNT=research
psyche run --model deepseek-flash-latest --effort high "Say hello."
```

Rhea uses the entry named by `RIYA_ACCOUNT` when `ICARUS_API_KEY` is unset.
A set value always wins, and nothing replaces it if it fails.

A Gemini API key works through Google's OpenAI-compatible endpoint:

```sh
psyche key set gemini
export PSYCHE_GATEWAY=RIYA
export PSYCHE_FORMAT=openai-responses
export ICARUS_BASE_URL=https://generativelanguage.googleapis.com/v1beta/openai
export RIYA_ACCOUNT=gemini
```

Rhea sends `--effort` as `reasoning_effort` and returns the thought signature of each
tool call, which Gemini requires. This route is tested against a local server, not yet
against Google. A Google subscription uses `PSYCHE_GATEWAY=antigravity-subscription`
instead.

| `ICARUS_API_KEY` | Where Rhea finds the key |
| --- | --- |
| unset | The keychain entry `psyche/RIYA_ACCOUNT` |
| `RIYA_KEYCHAIN:SERVICE/ACCOUNT` | That keychain entry. The service defaults to `psyche` |
| `RIYA_FILE:/absolute/path` | A private file with the key alone on one line |

### The system keychain

`psyche key check NAME` tests an entry and `psyche key delete NAME` removes it.
No command shows a key. A keychain key has 8 to 4096 visible ASCII characters.
Psyche reads it once at startup and never puts it in an environment variable, a
command argument or a file. It does not mask conversation text, so a key that a
person or tool puts in the conversation stays there.

- **macOS** uses the login keychain. Only the program that stored a key may read
  it without asking. After Psyche is rebuilt or updated, macOS asks for
  permission in a terminal and refuses elsewhere. Run `psyche key set` again to
  give the new program access.
- **Linux** uses `secret-tool` (`libsecret-tools` on Debian) and a Secret Service
  such as GNOME Keyring. Any program in your desktop session can read an
  unlocked keyring, including a shell command you approve.
- **Without a keychain**, as on most servers, Psyche stops with exit code 3
  before it opens a session. It waits at most 10 seconds, or 60 in a terminal
  where you may have to unlock the keyring. Use a `RIYA_FILE:` reference there.

### A key file

Keep the file outside the agent's working folder and session store, and out of
reach of tools. An unrestricted shell runs with the user's file access. Do not
approve commands that can expose the key. The core does not redact shell output.

Use HTTPS except for a loopback test server. The journal keeps the Responses
format. For each attempt the [transport](../crates/model/src/live/transport.rs)
converts that request to Chat Completions, including tools and structured
answers. Rhea keeps
provider reasoning in opaque blocks for replay with the same endpoint,
account and model. It never displays those blocks as answer text. Unsupported
history, such as encrypted Responses reasoning, fails before dispatch.
Use a fresh session when changing formats. A conflicting model or account
in the response stops the call.

For any other endpoint compatible with OpenAI Responses or Anthropic Messages,
set its `ICARUS_BASE_URL` and its own `ICARUS_API_KEY`. `PSYCHE_GATEWAY=external` names
this mode, and it also holds if you leave `PSYCHE_GATEWAY` unset beside those two. With
none of them set, Psyche uses a
[sign-in that it finds on this computer](#change-the-provider-in-a-conversation).
This mode rejects Rhea key references. A failed request leaves the
selected mode unchanged.

`PSYCHE_GATEWAY=omp-pass` and `PSYCHE_GATEWAY=coralbricks` select one of two optional services by
its key alone. See [OMP Pass](../apps/psyche-core/README.md#omp-pass) and
[CoralBricks](../apps/psyche-core/README.md#coralbricks).

## Change the provider in a conversation

Unless you set `PSYCHE_GATEWAY`, Psyche looks for the sign-ins of all the official
clients below and for the HTTP gateway in your settings. It reads only local files for
that and sends nothing. `psyche accounts` and `/accounts` list them, and `/model`
offers the models of each. The client of Antigravity can keep its sign-in in a system
keyring. On macOS Psyche looks for the name of that item in the login keychain if the
client is installed and `HOME` has a keychain folder. It never reads the item, so no dialog opens. Other keyrings are not
asked, and neither is one for an account with its own `config_dir`. Name the account in
`PSYCHE_SUBSCRIPTIONS` in that case.

Choosing a model of another provider takes effect with the next answer. Messages and
tool results go along. Encrypted reasoning does not, because only the provider that
wrote it can read it. Summaries follow the change at once. Memory, the world and
separate judgments stay on the provider the session opened with until you open the
session again. The journal records the provider, so a reopened session returns to it.

`PSYCHE_GATEWAY` keeps a session on one gateway. `/model` then refuses the others and
names the setting that each one needs.

## Use a subscription

Set `PSYCHE_GATEWAY=claude-subscription` to answer with a Claude subscription
through the official `claude` client on this computer. It needs no
`ICARUS_BASE_URL` or `ICARUS_API_KEY`.

```sh
export PSYCHE_GATEWAY=claude-subscription
psyche login claude
psyche run --model claude-opus-5-6 --effort high "Say hello."
```

Skip `psyche login` if you already use the client. The command runs the client's
own sign-in on your terminal. It prints a link and accepts a pasted code, so it
also works over a remote shell. To use several subscriptions, sign in under
a label of your own for each:

```sh
psyche login claude work
psyche login claude personal
psyche accounts                               # every account with its state
psyche accounts order claude personal work    # which come first. Without names, none
psyche accounts pin claude work               # start new conversations here
psyche accounts unpin claude
```

Psyche remembers the labels in `PSYCHE_HOME/subscriptions/accounts.json`, which
holds no credential and is readable only by you. Each new account gets a folder of
its own beside that file. The client's usual sign-in stays where it is and takes
part under the provider's name, such as `claude`.

A conversation stays with one account while it can. A new one goes to the account
with the most room left, unless you chose a pin or an order. To keep the list in
your environment instead, or to use folders that you made, set
`PSYCHE_SUBSCRIPTIONS`. It replaces the remembered list while it is set, and the
commands above then change nothing. A plain list of accounts works as well as an
object with a `pin`, an `order` or both:

```sh
export PSYCHE_SUBSCRIPTIONS='{"claude": {
  "pin": "work",
  "order": ["work", "personal"],
  "accounts": [
    {"account": "work", "config_dir": "/home/me/.claude-work"},
    {"account": "personal", "config_dir": "/home/me/.claude-personal"}
  ]
}}'
```

### Sign out

```sh
psyche logout claude work      # one account
psyche logout --all            # every sign-in that Psyche keeps itself
psyche logout key:openai       # a key in the system keychain
```

For an account that Psyche added, this signs the official client out in its own
folder, removes the folder and takes the label off the list. `psyche logout claude`
for the client's usual sign-in runs the client's own sign-out, so other programs
that use the client are signed out too. `--all` leaves those alone and names them.
Psyche deletes no file outside `PSYCHE_HOME`. A ChatGPT sign-in that belongs to
Codex can only be taken off the list, or ended with `psyche logout codex`.
Conversations that are already open keep their accounts until they close.

The full screen has the same commands as `/login`, `/logout` and `/accounts`. The
main agent can look at the accounts with
[`provider_auth`](../apps/psyche-core/README.md#sign-ins-from-a-conversation).

### Several accounts

`account` is a public label for receipts. Leave out `config_dir` for the client's
default folder. Without a list, Psyche uses the client's current sign-in,
including one selected with `CLAUDE_CONFIG_DIR`. `PSYCHE_CLAUDE_CLI` names the
executable when it is not in a usual place. Every sign-in stays on this computer.

When the provider refuses an account for a limit, Psyche moves to the next
sign-in without a warning. After the last one it stops and says when the first
limit resets. Until a refusal it keeps sending, whatever share of the plan is
used. Plans that bill every request, extra usage, credits and models with the
`[1m]` window work as the account allows, so an account with extra usage turned
on can be charged past its limit. Turn that off in the account settings, or
[choose when to leave it](#choose-when-to-leave-an-account). Check that the
provider's terms allow your use of several accounts. See
[how the connection works](../crates/model/README.md#official-subscriptions).

### ChatGPT over HTTP

`PSYCHE_GATEWAY=chatgpt-subscription` sends requests straight to ChatGPT over
HTTP. It starts no other program and reads no API key.

```sh
export PSYCHE_GATEWAY=chatgpt-subscription
psyche login chatgpt            # shows a link for a browser on this computer
psyche login chatgpt --device   # shows a code to enter in a browser anywhere
psyche run --model gpt-6.2-sol --effort high "Say hello."
```

If Codex is signed in to ChatGPT here, skip the login. Psyche then reads the Codex sign-in
and never changes it. When it expires, open Codex once to renew it. For several
accounts, name each one with `psyche login chatgpt ACCOUNT`, or list them. An account with a `config_dir` follows the Codex folder
at that path. Psyche signs in to the others itself with
`psyche login chatgpt ACCOUNT`.

```sh
export PSYCHE_SUBSCRIPTIONS='{"chatgpt": {
  "order": ["personal", "codex"],
  "accounts": [
    {"account": "personal"},
    {"account": "codex", "config_dir": "/home/me/.codex"}
  ]
}}'
```

`pin`, `order` and limits work as above. Credits in the account are used like the
plan itself. Background work defaults to `gpt-6-luna`.

### Choose when to leave an account

Psyche sets no limit of its own. To leave accounts before paid extra usage or
credits pay, set `PSYCHE_SUBSCRIPTION_LIMIT_PCT` to a number from 1 to 100. Psyche
then reads the use before a request and leaves an account that could be charged
once that percentage of an allowance is used. This counts for every provider. At
100 a request that crosses the limit can still cost money. An account without paid
usage goes on to its limit, and so does one whose use cannot be read.

### ChatGPT through the `codex` client

Set `PSYCHE_GATEWAY=codex-subscription` to answer with a ChatGPT subscription
through the official `codex` client. Everything above applies, with these names:

```sh
export PSYCHE_GATEWAY=codex-subscription
export PSYCHE_SUBSCRIPTIONS='{"codex": [
  {"account": "main"},
  {"account": "work", "config_dir": "/home/me/.codex-work"}
]}'
psyche login codex work
psyche run --model gpt-6.2-sol --effort high "Say hello."
```

`psyche login codex` shows a link and a short code. Open the link in a browser on
any computer and enter the code. The sign-in stays on the computer that asked,
which suits a server without a browser. If the account does not offer device
codes, turn them on in its ChatGPT security settings.

Without `config_dir` Psyche uses `~/.codex`, or `CODEX_HOME` if it is set. The
sign-in must be in that folder's `auth.json`. One kept in the system keyring is
not found, so run `psyche login codex` once. `PSYCHE_CODEX_CLI` names the
executable when it is not in a usual place.

This connection uses a ChatGPT sign-in, and not one with an API key. Plans that bill
every request and accounts with credits work too. The provider goes on with the
credits past a limit, unless you
[choose when to leave the account](#choose-when-to-leave-an-account).

### Use a Grok subscription

Install the official `grok` client, then select it:

```sh
export PSYCHE_GATEWAY=grok-subscription
psyche login grok
psyche run --model grok-4.6 --effort high "Say hello."
```

`psyche login grok` runs `grok login --device-auth` and prints a code to enter in
any browser. Skip it if the client is already signed in. Pay-as-you-go and prepaid
credits are used if they are on in the account. Add several accounts with `psyche login grok ACCOUNT`, or list them under `"grok"` in `PSYCHE_SUBSCRIPTIONS` with one `config_dir` each,
which the client knows as `GROK_HOME`. `PSYCHE_GROK_CLI` names the executable. Psyche never uses
`XAI_API_KEY` here, even at a limit. Each request starts the client anew and
sends the whole conversation, so long sessions use more of the allowance
than a resident client would.

`grok-direct-subscription` calls xAI without the client. It needs an OAuth client ID
that xAI issued to you or your product. Never use the ID of another program.

```sh
export PSYCHE_GATEWAY=grok-direct-subscription
export PSYCHE_GROK_OAUTH='{"client_id": "YOUR_CLIENT_ID"}'
psyche login grok-direct            # or add --device on a remote computer
```

xAI documents no way to check whether an account can be charged here. An older setting
with `paid_usage_off` still works, and that part has no effect. Use `scopes` and `callback_port` if your registration requires them, and `issuer`
with `api` for other xAI addresses. Tokens stay in
`PSYCHE_HOME/subscriptions/grok-direct` or the account's `config_dir`, readable only by
you. A shell command you approve can still read them.

This route was tested only against a local server. xAI has not published whether
`api.x.ai` accepts a subscription sign-in from a registered client.

### Use an Antigravity subscription

Install Google's official [Antigravity CLI](https://antigravity.google/docs/cli/acp/), then
select it:

```sh
export PSYCHE_GATEWAY=antigravity-subscription
psyche login antigravity
psyche run --model gemini-4-neon --effort high "Say hello."
```

`psyche login antigravity` runs `agy acp --login`. Skip it if the client is already signed
in. Psyche only starts this official client and never reads its credential.

Once the client is signed in, a new conversation takes this route without any setting, with
Gemini 4 Neon (`gemini-4-neon`) at `high` effort. ChatGPT and Claude come after it. A model or
gateway that you chose always comes first, and an installed client without a sign-in counts
as nothing. `psyche accounts` then says `no sign-in found`.

Models are the ones `agy models` lists, without the level at the end of the name. Use
`--effort` for the level. The client refuses a level that the model does not offer, and
Psyche shows that.
Background work defaults to `gemini-4-hydrogen`. Add several accounts with
`psyche login antigravity ACCOUNT`, or list them under `"antigravity"` in `PSYCHE_SUBSCRIPTIONS` with one `config_dir` each, which stands in for
`~/.gemini`. Separate accounts were tested only where the client keeps its sign-in in that
folder, not with a system keyring. `PSYCHE_ANTIGRAVITY_BIN` names the executable when it is
not in a usual place. An API key is never used.

The sign-in asks for a pasted code, so run it in a terminal. `psyche logout antigravity`
runs `agy logout`, which knows only the usual folder. For an account that Psyche added,
logout removes its folder, and a sign-in in a system keyring can remain.

Keep `useG1Credits` off in the client's settings if you want no paid credits. While it is
on, the client goes on with them past a limit, unless you
[choose when to leave the account](#choose-when-to-leave-an-account). Conversations also
appear in the client's own history.

## Lend accounts to worker computers

If the worker takes jobs from `psyche fleet serve`, you need no token. Set `PSYCHE_HUB` as
below and name the models and accounts
[with the job](../apps/psyche-core/README.md#let-jobs-use-your-model-accounts). The steps
here are for programs that are not a job of that hub.

A build server can answer with the accounts of your main computer, the hub. Its
disk holds no provider key and no sign-in, only a token that expires. On the hub,
list the accounts that workers may use and start serving:

```sh
export PSYCHE_KEY_RESEARCH=RIYA_KEYCHAIN:research
export PSYCHE_HUB='{
  "api": {"research": {"url": "https://api.experientiallabs.ai/v1",
    "wire_format": "openai-chat", "api_key_env": "PSYCHE_KEY_RESEARCH"}},
  "subscriptions": {"claude": ["work"]}
}'
psyche hub serve --bind 100.101.102.103      # this computer's Tailscale address
psyche hub token --worker build --run nightly \
  --model deepseek-flash-latest --account research --hours 12
```

`token` prints the token once. Store it on the worker with
`psyche key set hub`, or in a private file as `RIYA_FILE:/absolute/path`, and
choose the hub there:

```sh
export PSYCHE_GATEWAY=hub
export PSYCHE_FORMAT=openai-responses        # the format of the route
export ICARUS_BASE_URL=http://100.101.102.103:7979
export ICARUS_API_KEY=RIYA_KEYCHAIN:hub
export PSYCHE_BACKGROUND_MODEL=deepseek-flash-latest
psyche run --model deepseek-flash-latest "Say hello."
```

`RIYA_ACCOUNT` names the route, here `research` or `claude`, if the token allows
more than one. The token must name every model that the worker uses, background
work included.

- **Subscriptions are off** until their account is listed in `PSYCHE_HUB`. Use them
  only for your own worker computers, and check that the provider's terms allow it.
- **The network stays private.** A Tailscale or WireGuard address works as it is.
  A LAN address needs `--tls-cert` and `--tls-key`, and the worker names the
  authority in `RIYA_HUB_CA`. A public address is always refused.
- **`psyche hub revoke ID`** ends a token and its running calls within a second. Other
  workers go on. `psyche hub status` lists the tokens and what each one used.
- **No limit on model tokens** applies unless you add `--budget TOKENS` to `psyche hub token`.
  Everything a worker uses is counted either way.
- **A broken connection** never repeats a call by itself. The worker asks the hub what
  happened. If the answer had begun, the outcome stays unknown and is reported.

The worker never sends hub traffic through a proxy from its environment. The
[relay guide](../crates/model-relay/README.md) describes the protocol and limits.

## Register a model

A host can register each model once. Rhea then tries its options with short
requests and records which ones really worked. The record is information: an option
that failed or was never tried is still sent if somebody chooses it, and the
provider answers. A newer client or another endpoint marks the record as stale and
warns. Rhea tries again only on request. See
[Verified capabilities](../crates/model/README.md#verified-capabilities).
The `psyche` command does not register models yet.

A product reads its accounts and registered models through
[one adapter](../crates/model/README.md#show-accounts-and-models). It also offers
a connection check and a new probe. Rhea knows no jobs for models, so the product
picks them and decides whether to show any settings. `psyche accounts` uses the
same adapter.

## Check a receipt

The [model Outlet](../crates/model/README.md) reports cumulative token counts.
A stop closes the stream. A missing final marker or a provider error prevents
tool dispatch. Both paths retain the latest reported usage. Unknown amounts
stay absent, including charges the provider only sends at the end.

A host can attach `Gateway::with_riya_receipts` to receive a `RiyaReceipt` per
attempt, including cancellation and drop. It pairs the measurement with
inclusive prompt tokens and the provider's decimal USD charge from
`usage.cost_usd` or `usage.cost`. The built-in journal stores the model, account,
timings and normalized counts. Its current format has no monetary field.
Only the [core](../docs/decisions/0005-psyche-proposes-core-commits.md) commits records.

Run the gateway and [core integration tests](../apps/psyche-core/tests/background.rs)
against local test providers from the workspace root.

```sh
cargo test --locked -p psys-model --lib
cargo test --locked -p psys --test background
```

The separate [recovery check](smoke.py) expects four failed attempts
followed by a successful second run, which finishes the interrupted turn
before it answers the new message.

```sh
cargo build --locked -p psys -p psys-tools -p psys-mock-gateway
python3 model-gateway/smoke.py
```
