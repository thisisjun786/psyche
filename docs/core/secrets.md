# Secrets and redaction

> The [permissions domain](../../core/src/permissions/secrets.rs) defines vault operations and audit records. The [core is excluded from the build](../development/not-running-yet.md#jobs-that-are-missing). Issue numbers below refer to the original LINA design.

## Trust boundary

The vault holds agent credentials. A person's own passwords stay in their password manager (owner decision, 2026-12-19).

The [`op` backend](../../core/src/permissions/secrets/op.rs) reads and writes one 1Password vault. The `secrets` tool can change, archive or delete any item in it that the service account may write, including items created elsewhere. The original plan included a dedicated, non-deleting connector (#2138) and an independent agent store (#2140).

### Where a value can exist in plaintext

The table covers vault values and MCP OAuth tokens as the code handles them today. It leaves out credentials the operator sets in the core's environment or in `mcp.json`. The last column names the open issue that narrows a row.

| Holder | Plaintext today | Lifetime | Not built yet |
| --- | --- | --- | --- |
| Source manager (1Password) | Yes, it is the source. 1Password encrypts items at rest and decrypts them on the client. | While the item exists | - |
| Connector process (`op`) | A read decrypts the whole item, not only the named field. A write receives the item on stdin. | One command, stopped after 30 seconds. `op` also keeps its default cache between commands, which [1Password says](https://www.1password.dev/cli/reference) its daemon holds encrypted in memory and cannot decrypt. | Reads of named fields only (#2138) |
| Core process | Vault items and MCP OAuth grants in memory. | Vault items for one request or tool call, OAuth grants until revocation or shutdown. Memory is released without wiping. | Planned sealing of values to a single run (#2141). |
| Core database and its backups | Titles, field labels and item IDs, not values. A share link in a stored tool result is an exception (see below). A value a person types in a conversation is a message, and only [pattern masking](#redaction-contractsmasking) keeps it out. | As long as the message is kept. A backup keeps its copy until it is pruned ([storage backup](storage.md#lina-core-storage-backup)). | - |
| Conversation scratch file | A value that the `file` source of the `secrets` tool reads from `$TMPDIR`. | Until the vault write succeeds. A failed write leaves the file until the daily sweep removes the folder, 30 days after its last write. | - |
| MCP OAuth grant files | Access token, refresh token and client secret, unencrypted in a file of mode `0600` ([MCP OAuth grants](#mcp-oauth-grants)). | Until the grant is revoked. A refresh replaces the access token, and the refresh token when the provider sends a new one. | Encryption at rest (#2147) |
| Model requests, logs, run activity and records | None by design: LINA gives them names and masks the values it holds. This is not a guarantee, see below. | - | #633, #2143 |

A value can still reach a model or a record in these ways:

- The person types it in a conversation and pattern masking does not recognize it. The `text` source of the `secrets` tool works this way: the model writes the value into the call.
- A command transforms it before printing or writing it ([current limits](#worker-runs-and-current-limits)).
- `share` answers the model with the share link. The link's fragment [holds the key](https://agilebits.github.io/security-design/share.html) to the shared copy, and 1Password opens it only for the approved addresses.

### Limits inherited from the source manager

LINA cannot fix the cryptography of the manager it reads from. For 1Password, as of December 2026, its [security design white paper](https://agilebits.github.io/security-design/) (release 0.5.3, 2026-10-28) says:

- **Vault keys are wrapped with RSA.** Each member's copy of a vault key is encrypted with that member's public key, using [RSA-OAEP with 2048-bit moduli](https://agilebits.github.io/security-design/secureItems.html). RSA is not post-quantum. The items themselves use AES-256-GCM.
- **Public keys are not authenticated.** Users have ["no robust method"](https://agilebits.github.io/security-design/mitm.html) to verify that a public key belongs to the intended recipient. A malicious or compromised 1Password server could substitute its own key when a vault is shared or recovered, and so obtain the vault key.

"Post-quantum" in LINA's documentation covers only paths LINA owns (#2144). It never covers how an outside manager stores, shares or syncs an item.

## Vault invariants and `op` backend

1. **Name-only references.** Models, briefs, tasks, cards, DB rows, and events hold only item titles and field labels, apart from the [listed exceptions](#where-a-value-can-exist-in-plaintext). The `Secret` wrapper cannot be formatted, logged, or serialized.
2. **Cleared child environment.** `Op` runs `op` (`>= 2.23.0`, 30s timeout) with only `PATH`, `HOME`, and `OP_SERVICE_ACCOUNT_TOKEN`, passing JSON payloads over stdin. The core caches no value; `op` keeps its own [default cache](#where-a-value-can-exist-in-plaintext). Mutations (`add`, `change`, `archive`, `delete`) serialize behind an in-process write lock, never retry on timeout, and omit `stderr` on writes. `psyche-agent-runtime` children launch with `env_clear()` ([engine.md](engine.md#process-isolation-and-lina-entry)), so `LINA_SECRETS_TOKEN` and `OP_*` never enter engine shells.
3. **Unique item titles.** Every operation (`list`, `use`, `add`, `change`, `archive`, `delete`, `share`) requires a unique title match in the single configured vault; duplicates refuse without mutating.
4. **Minimum length.** `use` refuses values shorter than 8 characters because short literals cannot be masked reliably.
5. **Audit trail.** Every vault operation logs titles/labels (never values or hashes) to `permissions.secret_uses`; `permissions.connections` records the last real vault check per item.

Tool actions (`secrets`): `list`, `add`, `change`, `archive` (no card; records a decision and notice in goal sessions), `delete` (`secret_delete` approval card), and `share` (`secret_share` approval card, `--view-once`). Field sources are `generate` (32 alnum), `file` (from conversation `$TMPDIR`, deleted after write), or `text`.

The `op` backend requires a service account with access to the configured vault.

## Redaction (`contracts/masking`)

The core and the node share the crate `psyche-masking`; in the core it is `permissions::redact`. Before model requests, tool outputs, logs, or persisted records leave `lina-core`, `redact` masks sensitive values as `«redacted-secret»` or `«redacted:<prefix>…»`:
- `file_content`: masks known token prefixes (`sk-`, `ghp_`), also after a hyphen unless the text goes on as an ordinary name, URL credentials, `Authorization` and API-key headers (`x-api-key`, `x-goog-api-key`, `api-key`, `apikey`, `x-api-token`, `x-auth-token`, `x-access-token`), a `Bearer` token outside of a header, Telegram bot tokens, `eyJ` JWTs, private key blocks, shell rc assignments (`API_KEY=…`), and secret-named JSON/quoted/form/colon fields while sparing benign names (`token_count`, `password_policy`, `keyboard`, `tokenizer`), prose, paths, and `$` refs. A name that always means a secret (`password`, `passcode`, `pw`, `pin`, `token`, `api_key`, and Korean `비밀번호`, `비번`, `암호`, `핀 번호`, `API 키`) masks any value. A name that also heads plain text (`key`, `secret`, `pass`, `auth`, Korean `키`, `토큰`) masks the value only when it looks like a secret: eight or more characters mixing letters and digits, or sixteen or more with random case. `url_credentials` applies the same test to the values of `key`, `code`, `session` and `auth`. A label of a short-lived sign-in code (`OTP`, `verification code`, `one-time code`, `2FA code`, `security code`, `pin code`, `verificationCode`, and Korean `인증번호`, `인증 코드`, `보안코드`, `일회용 번호`) masks a value of four or more characters that holds a digit, so `OTP is enabled` and `인증번호 6자리` stay. A booking's `confirmation code`, a card payment's `승인번호`, an `error code` and a `promo code` are work text and stay.
- `exact` / `Exact`: replaces exact bytes of held core secrets.
- `Held`: the lines of a file's private key blocks. An engine result names the files it came from, and the core reads each (up to 1 MiB) before masking it, so a line of a key block shows as `[REDACTED PRIVATE KEY]` in a range or a search that has neither marker line. A shell rc file sets secrets in more forms than masking can tell (`readonly`, `declare -x`), so the engine's read and search of one stay refused.

## MCP OAuth grants

Permissions binds each exact agent, route and account to a unique grant ID under `$LINA_HOME/mcp-tokens/grants/`. Sign in again after upgrading from name-based files. Those files do not establish the agent and account. Remove them after confirming the new connection.

The core stores the access token, refresh token and generation in one private file. It writes a new sibling with mode `0600`, syncs the file, renames it and syncs the directory. A failed write before rename leaves the old pair intact and stops the route. Before a refresh the core writes and removes a trial file of the same size. If that fails, it asks the provider for nothing, and the grant and its route stay. Revocation clears the pair and advances the generation. A refresh that finishes later cannot publish its result.

After a sign-in ends, the core holds a copy of its old access in memory to [check whether it still works and to revoke it at the provider](mcp.md#end-access) when you ask for that, for ten minutes at most. The copy includes the client secret and the tokens of a sign-in that was still running. No route reads the copy, and it is never written to disk. The grant's file keeps when the sign-in ended, what the check found and how the provider answered the revocation, without a token, header, address or answer of the server. A turn that is still running goes on masking the old values until it ends.

The engine receives a session bearer scoped to one grant. The core masks raw, JSON-escaped and URL-encoded values during exchange. Provider error bodies stay out of logs. The [callback page](mcp.md#callback-page) receives the authorization code in its address. The core never logs that address, answers with `Cache-Control: no-store` and `Referrer-Policy: no-referrer`, and redirects a finished sign-in to a page without a query. Session masks cover both generations during rotation and are released with the turn. See [owner sign-in](mcp.md#remote-sign-in).

## Worker runs and current limits

The [task secrets migration](../../storage-engine/postgres/migrations/0134_task_secrets.sql) stores item titles, field labels and environment variable names. Values stay out of task records. The [vault audit interface](../../core/src/permissions/secrets.rs) records use by run or call.

In the original worker design (lina#572), the latest decision in the person's own words had to authorize each named item before queueing and again at claim. A refusal took precedence, a bare yes was insufficient and archiving or deleting the item withdrew permission. [Message extraction](../../core/src/talk/said.rs) distinguishes typed words from attachments and card questions. The core still declares `mod grounds`, but the implementation and worker dispatch code are absent here.

The original handoff used base64 over a protected connection and injected values into the run environment. Base64 provides no confidentiality. Child processes could read those values, and literal masking of logs, commits and uploads could miss transformed values.

**Current limits (conversations).** In conversation shell commands, the model writes the command sent to `psyche-agent-runtime`. A command that transforms a secret before printing or writing it can evade string masking. Fixed per-service recipes where the model names a service without writing raw commands are not built yet.
