---
name: design-dialogue
disable-model-invocation: true
description: "The design-map kit's method: settle a design with its owner one question at a time, then record each decision in the design map's feed and cards, keep undecided points as open gates, and prepare the implementation brief once the owner says a card is aligned."
---
Turn a conversation about a design into checked decisions that the next implementer can act on. The map holds results only. Keep the conversation itself, and any note about the people in it, outside the repository.

In Psyche Core the person has the same commands: `/map check`, `/map`, `/map brief <id>` and `/map record`. Ask them to type one where a step below names `psyche-design-map` and the program is not available.

## Before asking

1. Run `psyche-design-map check`. Stop and report the faults if it fails: a broken map cannot take a new decision.
2. Run `psyche-design-map brief` for the list, then `psyche-design-map brief <id>` for each card the request touches. Read its evidence and linked decisions.
3. Settle what the code, the evidence or a small experiment can answer. Bring the owner only what changes the product's behavior, cost, priorities or a boundary that is hard to undo.

## The dialogue

1. Ask one question at a time. Give a concrete situation, two or three options with what each costs, and the one you recommend.
2. Repeat the answer in one sentence and get it confirmed before recording it. Silence, a change of subject or your own recommendation is no decision.
3. When an answer overturns an earlier decision, say which one.
4. When the owner cannot decide yet, record a gate and go on with a question that does not depend on it.

## Record each answer

Write one JSON file per decision outside the repository and run `psyche-design-map record <file>`. In Psyche Core give the person the JSON on one line to paste after `/map record`:

```json
{"id": "whole-stay", "kind": "decided", "date": "2026-02-10", "title": "Check the whole stay",
 "now": "Depth is checked at the lowest tide of the stay.", "item_ids": ["berths/assign-by-draft"]}
```

- `decided` settles a point. `changed` overturns one and needs `was`, the earlier line word for word, so the card drops it.
- `gate` keeps a point open. Its cards cannot open an implementation issue. To settle a gate, record a decision with the same `id` that names all of its cards.
- `item_ids` names every card the decision binds. The command writes the feed and those cards together, and refuses text that is too long or holds a private path or address. Shorten the decision instead of splitting it into fragments.
- Add `--aligned` only after the owner has said the dialogue on these cards is finished.

If the answers change what a card must keep, must avoid or must prove, edit those lines in `.design-map/map.json` too. Each `done_when` line names a result a test can show. Then run `psyche-design-map check` again.

## Hand over

1. Run `psyche-design-map issue <id>`. It refuses a card with an open gate and names the existing issue if there is one. Opening the issue is a step outside this method: ask first unless the task allows it, and follow the repository's language rules for the text. Then run `psyche-design-map link <id> <number>`.
2. Save `psyche-design-map brief <id> --agent` as `brief.md`. The implementer answers its Pre-Code Gate before writing code.
3. Write `decisions.md` with each recorded ID, the card it changed, and every gate still open. Name both files under `artifacts`.

## Rules

- Never mark a card `verified` here. That takes passed checks for each `done_when` line and the commit they ran on.
- Never edit the generated summary by hand. `psyche-design-map doc` renders it.
- Report a refused command with its message. Do not weaken a limit, a path or a gate to get past it.
