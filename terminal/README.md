# Psyche Terminal

Follow the [Psyche Core installation guide](../apps/psyche-core/README.md).
The installation puts `psyche-terminal`, `psyche` and `psyche-worker` together.
In a project folder, run `psyche`. It opens this screen on a new conversation.
`psyche resume` opens the latest one instead, and `psyche resume SESSION` a
chosen one. `psyche-terminal --session ID` also creates a session with that ID.
Use the same gateway settings and working folder rules as for `psyche chat`.

| Key | Action |
| --- | --- |
| Enter | Send a message. During work, queue a follow-up. |
| Ctrl+J | Insert a line break. Bracketed paste keeps multiple lines together. |
| Ctrl+C | Request a stop. When idle, close the session. |
| Ctrl+O | Expand or fold finished steps. Failures stay visible. |
| `/` | Open the menu of commands. |
| Page Up / Page Down | Scroll the conversation or the focused view. |
| F1 / F2 / F3 | Open a recent session from the start screen, those of this folder first. |
| Tab or an arrow at 160 columns or wider | Focus changed files. Use Up and Down to select, Enter to read, and Esc or Tab to return. |

The panel takes what is left beside a 108-column conversation. Narrower
windows show only the conversation. A scrolled view stays in place while new
text arrives. When space is short, the status line keeps the work state and
drops the command hint, path, Git status and usage first.

## Commands

Type `/` to see the commands that work right now, and more letters to narrow
them. Up and Down, or Ctrl+P and Ctrl+N, move the selection. Tab completes it.
Enter runs it, or leaves room for the text it needs. Esc hides the menu and
keeps what you typed. `/resume`, `/skill`, `/effort`, `/plan`, `/map` and
`/contacts` also offer their arguments. `/help` lists everything.

| Command | Action |
| --- | --- |
| `/new`, `/clear` | Start a new conversation on the same screen. |
| `/resume [ID]` | Choose an earlier conversation, or name one by ID, name or number. |
| `/open ID` | The same, and an unknown ID creates a session. |
| `/sessions` | List recent conversations. |
| `/fork [NEW_ID]` | Continue in a copy. The original stays as it was. |
| `/exit`, `/quit`, `/close` | Leave. |
| `/status`, `/history`, `/cache` | Show the session and model, the numbered messages, or cache use. |
| `/stop`, `/interrupt TEXT`, `/follow TEXT` | Stop work, redirect it now, or queue a message. |
| `/forget SEQ` | Withdraw a message by its number in `/history`. |
| `/compact [NOTE]` | Have the model summarize the earlier messages before it answers the next one. |
| `/shorten TEXT` | Replace the earlier messages with your own summary. |
| `/model [NAME]`, `/effort [LEVEL]` | Show or change them for the next answers. A new model starts with its default effort. |

[Skills, plan mode and the design map](../apps/psyche-core/README.md#use-a-reviewed-skill)
work as in `psyche chat`, and so do the commands for corrections and open
decisions. Stop the work before you switch, copy or leave, and wait for the core
to confirm the stop.

A line that looks like a mistyped command stays in the input bar with a hint.
Press Enter again to send it as a message.

The coding agent works in the folder without asking. See
[what runs without a question](../apps/psyche-core/README.md#what-runs-without-a-question).
A permission question opens in a band at the bottom of the screen. A long one
takes over the whole screen. Let go of the keys, then read
the entire proposal with Page Down or Down. Enter refuses by default.
Only after the last page can Tab select **Allow once** and Enter confirm it.
Esc refuses. Press `r` to add an optional refusal reason, then Enter to
refuse with it. A revised proposal starts over. An unknown outcome means the
action may already have happened. Allowing it could repeat the effect.

The screen draws its own 24-bit colors on the terminal's background. Your
messages, the input bar and permission questions get a tinted band. The dark
palette is the default. A `COLORFGBG` that ends in `7` or `15` selects the light
one. If a light terminal does not set it, start with `COLORFGBG='0;15'`.
Set `NO_COLOR` to turn off every color and bold. Brackets, arrows and labels
still tell the parts apart.
Set `PSYCHE_AMBIGUOUS_WIDTH=2` if the terminal draws ambiguous characters
two cells wide. The terminal's input method owns unfinished composition.

The [app](../apps/psyche-core/terminal/) uses the public
[JSONL protocol](../apps/psyche-core/PROTOCOL.md), `psyche sessions --jsonl`,
`psyche cache` and `psyche fork`.
Core v1 supplies tool outcomes, exact arguments and whether an action is
reversible. The question shows that status above the proposal. Only an exact
edit that an inverse edit may undo counts as reversible. That is no guarantee,
since the file may hold the same text elsewhere. Anything else, or a missing
status, is irreversible. Both kinds start on **Refuse**.
Core returns an accepted refusal reason in its receipt. It stays out of the
journal, history and model input.
The file panel reads local Git status and previews regular UTF-8 files up to
64 KiB. For a tracked file it shows the lines changed since the last commit.
The `+` and `-` counts leave out untracked files. Past 256 KiB of changes the
panel shows whole files without counts. Repositories with external clean
filters have no preview.

The [project licence](../LICENSE) covers this app.
Keep both [interface and Markdown notices](../docs/licenses.md) with copies.
