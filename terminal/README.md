# Psyche Terminal

Follow the [Psyche Core installation guide](../apps/psyche-core/README.md).
The installation puts `psyche-terminal`, `psyche` and `psyche-worker` together.
In a project folder, run `psyche`. It opens this screen on the folder's last
conversation. `psyche-terminal` starts a new one, and `psyche-terminal --session ID`
opens a chosen one.
Use the same gateway settings and working folder rules as for `psyche chat`.

| Key | Action |
| --- | --- |
| Enter | Send a message. During work, queue a follow-up. |
| Ctrl+J | Insert a line break. Bracketed paste keeps multiple lines together. |
| Ctrl+C | Request a stop. When idle, close the session. |
| Ctrl+O | Expand or fold finished steps. Failures stay visible. |
| Page Up / Page Down | Scroll the conversation or the focused view. |
| F1 / F2 / F3 | Open a recent session from the start screen. |
| Tab or an arrow at 160 columns or wider | Focus changed files. Use Up and Down to select, Enter to read, and Esc or Tab to return. |

The panel takes what is left beside a 108-column conversation. Narrower
windows show only the conversation. A scrolled view stays in place while new
text arrives. When space is short, the status line keeps the work state and
drops the path, Git status and usage first.

Use `/open ID` while idle to switch sessions. An unknown ID creates a session.
Use `/interrupt TEXT` to interrupt work with new instructions. Wait for the
core to confirm a stop before starting again.

The coding agent works in the folder without asking. See
[what runs without a question](../apps/psyche-core/README.md#what-runs-without-a-question).
A permission question takes over the screen. Let go of the keys, then read
the entire proposal with Page Down or Down. Enter refuses by default.
Only after the last page can Tab select **Allow once** and Enter confirm it.
Esc refuses. Press `r` to add an optional refusal reason, then Enter to
refuse with it. A revised proposal starts over. An unknown outcome means the
action may already have happened. Allowing it could repeat the effect.

The screen uses the terminal's colors. Set `NO_COLOR` to disable the input
tint. Without a recognized `COLORFGBG` background it draws only the brackets.
Set `PSYCHE_AMBIGUOUS_WIDTH=2` if the terminal draws ambiguous characters
two cells wide. The terminal's input method owns unfinished composition.

The [app](../apps/psyche-core/terminal/) uses the public
[JSONL protocol](../apps/psyche-core/PROTOCOL.md) and `psyche sessions`.
Core v1 supplies tool outcomes, exact arguments and whether an action is
reversible. The question shows that status above the proposal. Only an exact
edit that an inverse edit may undo counts as reversible. That is no guarantee,
since the file may hold the same text elsewhere. Anything else, or a missing
status, is irreversible. Both kinds start on **Refuse**.
Core returns an accepted refusal reason in its receipt. It stays out of the
journal, history and model input.
The file panel reads local Git status and previews regular UTF-8 files up to
64 KiB. Repositories with external clean filters have no preview.

The [Psyche Core license](../apps/psyche-core/LICENSE) covers this app.
Keep both [interface and Markdown notices](../docs/licenses.md) with copies.
