# Psyche Terminal

Follow the [Psyche Core installation guide](../apps/psyche-core/README.md).
The installation puts `psyche-terminal`, `psyche` and `psyche-worker` together.
In a project folder, run `psyche`. It opens this screen on a new conversation.
`psyche resume` opens the latest one instead, and `psyche resume SESSION` a
chosen one. `psyche-terminal --session ID` also creates a session with that ID.
Use the same gateway settings and working folder rules as for `psyche chat`.

| Key | Action |
| --- | --- |
| Enter | Send a message. During work, steer it: the agent stops the current step and reads your words next. Until the conversation is open, the message waits above the composer and then goes out by itself. It never redirects work that was already going on. |
| Shift+Enter, Option+Enter, Ctrl+J | Insert a line break. Shift+Enter needs a terminal with the Kitty keyboard protocol. |
| Ctrl+C | Request a stop. When idle, close an open menu or sheet, then clear the input. On an empty input, press it twice to leave. |
| Ctrl+D | Leave when nothing runs. Unsent text needs it twice. |
| Ctrl+O | Show or hide every step the agent took. |
| Alt+, / Alt+. | Think one level less or more from the next answer on. A click on the effort in the status line opens its sheet. |
| `/` | Open the menu of commands. |
| Page Up / Page Down | Scroll the conversation or the focused view. |
| Mouse wheel | Scroll what the pointer is over, the conversation or the sidebar. Hold Shift to select text as usual. |
| Drag the sidebar's left edge | Change its width. |
| F1 / F2 / F3 | Open a recent session from the start screen, those of this folder first. |
| Tab at 140 columns or wider | Focus changed files. Use Up and Down to select, Enter to read, and Esc or Tab to return. |

### Edit the input

The same keys work in the reason for a refusal.

| Key | Action |
| --- | --- |
| Up / Down | Move between lines. From the first or last one, go through earlier input. |
| Option+Left / Option+Right, Alt+B / Alt+F | One word back or on. |
| Ctrl+A / Ctrl+E, Cmd+Left / Cmd+Right | Start or end of the line. |
| Option+Backspace, Ctrl+W | Delete the word before the cursor. |
| Option+Delete, Alt+D | Delete the word after it. |
| Ctrl+U, Cmd+Backspace | Delete to the start of the line, and there the line break before it. |
| Ctrl+K | Delete to the end of the line, and there the line break after it. |
| Shift with any of the arrows, Home or End above | Select. Typing, pasting or deleting replaces the selection. |
| Cmd+A | Select everything, if the terminal passes the key on. |
| Ctrl+Z, Cmd+Z, Ctrl+_ | Undo, word by word. |

Shortcuts also work while the Korean input method is on. Some terminals keep
Cmd keys for themselves, and many on macOS need a setting that makes Option
act as Alt.

Everything you send, or clear with Ctrl+C, comes back with Up. What you were
writing waits below it, and the last Down returns to it. This history lives in
memory until you close the program. It leaves out `/login` and `/forget` lines and
every message that you withdraw.

A paste of more than 10 lines or 1,000 characters shows as `[Pasted 30 lines]`.
It moves and is deleted in one piece, and the whole text is sent.

While the agent works, one line above the input bar names the file, command or
search it is on. While the model thinks, the line keeps the open item of its work
list, or the number of steps and the last thing it did. It goes away with the
answer. What the agent says between steps stays in the conversation as a quiet
note marked `›`, above the answer. An error, a permission question and a step
whose outcome is unknown stay there as well.

Your words during work show `↪ steer`, with `steering…` until the agent reads
them. To let the work finish first, use `/follow TEXT`. The message waits in the
`Queued:` tray above the input bar and joins the conversation when its turn
comes. A steered command may already have changed files or sent data.

The status line shows the folder and branch, the model with its effort, how full
the context is and how much input came from the cache. Plan mode and running
workers add a badge. An effort that you choose during work shows as
`high → low next` and applies once the work ends. If a judge is sure that another
effort suits messages like the last one better, the line ends with
`try /effort LEVEL` until the next message. When space is short, less important
parts go first.

## Sidebar

From 140 columns a sidebar stands to the right of the conversation. It takes 38
columns and leaves the rest to the conversation. Drag its left edge with the mouse
to change that, between 26 columns and half of the window. The width lasts until
you close the program.

| Section | Content |
| --- | --- |
| Session | Folder, branch, model, effort, session ID and tokens |
| Agents | What the main agent does now, each running worker with its task and time, and the last five that ended with their outcome, short session ID and time |
| Engines | What Atropos, Lachesis and Clotho are doing, the first two under their old names Moirai and Pieria, while `/debug` is on. Lachesis lists corrections and check-ins below its rules, and says how often in a row its judgments failed and why, from the second failure on |
| Changes | Changed files. Only in a Git repository |

`/debug`, `/debug on` and `/debug off` show or hide the engines. They start
shown. In a narrower window, running workers and the engines each take one line
above the input bar. If an engine fails several times in a row or gives up on a
step, one line in the conversation says so.

## Commands

Type `/` to see the commands that work right now, and more letters to narrow
them. Up and Down, or Ctrl+P and Ctrl+N, move the selection. Tab completes it.
Enter runs it, or leaves room for the text it needs. Esc hides the menu and
keeps what you typed. `/model`, `/effort`, `/resume` and `/skill` alone open a
[sheet](#choose-from-a-sheet). `/resume`, `/skill`, `/effort`, `/plan`, `/map`,
`/contacts`, `/login`, `/logout` and `/accounts` also offer their arguments. `/help` lists everything.

Inside a message, `/` at the start of a word offers `/effort`, `/model`,
`/compact` and `/skill`. Enter still sends the message as it stands. Choose a
command with Up, Down or Tab first, and Enter runs it and takes only its name out
of your text. A skill goes out together with the message. Paths, addresses and
pasted text open no menu.

| Command | Action |
| --- | --- |
| `/new`, `/clear` | Start a new conversation on the same screen. |
| `/resume [ID]` | Choose an earlier conversation from a sheet, or name one by ID, name or number. |
| `/open ID` | The same, and an unknown ID creates a session. |
| `/sessions` | List recent conversations. |
| `/fork [NEW_ID]` | Continue in a copy. The original stays as it was. |
| `/exit`, `/quit`, `/close` | Leave. |
| `/status`, `/history`, `/cache` | Show the session and model, the numbered messages, or cache use. |
| `/stop`, `/interrupt TEXT`, `/follow TEXT` | Stop work, redirect it now as Enter does, or queue a message. |
| `/debug [on\|off]` | Show or hide the background engines. |
| `/forget SEQ` | Withdraw a message by its number in `/history`. |
| `/compact [NOTE]` | Have the model summarize the earlier messages before it answers the next one. |
| `/shorten TEXT` | Replace the earlier messages with your own summary. |
| `/model [NAME]`, `/effort [LEVEL]` | Choose them for the next answers from a sheet, or name one. A model that you name starts with its default effort. |
| `/accounts [pin\|unpin\|order ...]` | Show sign-ins and stored keys, or choose which account comes first. After `order`, put a label with spaces in quotes. |
| `/login PROVIDER [ACCOUNT]` | Sign in beside the conversation. The link or code appears only on this screen. |
| `/logout PROVIDER [ACCOUNT]` | Sign out. `key:NAME` deletes a stored key. |

### Choose from a sheet

The sheet stands above the input bar and takes the keys until it closes.

| Key | Action |
| --- | --- |
| Letters, Backspace | Filter the list. Every word has to match. Ctrl+U starts over. |
| Up / Down, Page Up / Page Down, Home / End, wheel, click | Move the selection. |
| Left / Right | Turn the effort dial in the sheets for the model and the effort. |
| Tab | In the model sheet, give Up, Down and the number keys to the dial, or take them back. |
| 1 to 5 | Jump to a level on the dial. |
| Enter | Apply the selection, the model and effort together. |
| Esc, Ctrl+C | Close the sheet and change nothing. While work goes on, Ctrl+C stops the work. |

`/model` lists the models of every provider signed in on this computer, in one group
each, with the one in use first. The heading says whether the provider is ready or
when its limit ends, and where the names come from: the list of a gateway, the one
that the Codex client saved for a ChatGPT account, or published names. The filter
finds models by provider too. Choosing a model of another provider moves the
conversation there from the next answer on, with its messages and tool results.
Reasoning that only the earlier provider can read stays behind. The dial shows only the levels that Core and the
list allow for the model. Type any other ID in full to use it, or
`PROVIDER:ID` to say where it goes. If you set `PSYCHE_GATEWAY`, the conversation
keeps to that gateway, and the sheet names the setting that each other one needs.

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
still tell the parts apart, and selected text stays reversed.
Set `PSYCHE_AMBIGUOUS_WIDTH=2` if the terminal draws ambiguous characters
two cells wide. The terminal's input method owns unfinished composition.

The [app](../apps/psyche-core/terminal/) uses the public
[JSONL protocol](../apps/psyche-core/PROTOCOL.md), `psyche sessions --jsonl`,
`psyche cache`, `psyche fork`, `psyche accounts`, `psyche login` and `psyche logout`.
Leaving a conversation ends a sign-in that still waits.
Core v1 supplies tool outcomes, exact arguments and whether an action is
reversible. The question shows that status above the proposal. Only an exact
edit that an inverse edit may undo counts as reversible. That is no guarantee,
since the file may hold the same text elsewhere. Anything else, or a missing
status, is irreversible. Both kinds start on **Refuse**.
Core returns an accepted refusal reason in its receipt. It stays out of the
journal, history and model input.
The list of changes reads local Git status and previews regular UTF-8 files up to
64 KiB. For a tracked file it shows the lines changed since the last commit.
The `+` and `-` counts leave out untracked files. Past 256 KiB of changes the
panel shows whole files without counts. Repositories with external clean
filters have no preview.

The [project licence](../LICENSE) covers this app.
Keep both [interface and Markdown notices](../docs/licenses.md) with copies.
