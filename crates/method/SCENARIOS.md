# Official scenarios

A scenario that a person makes in conversation has its own form in the [Scenario Studio](README.md#scenario-studio).

Call [`Scenario::parse`](src/format/scenario.rs) with the file stem, YAML text and a `Catalog` of parsed kits, available playbook keys and retired IDs. A pack keeps one YAML file per scenario in its `scenarios/` folder, named by its ID, and lists removed IDs in `retired.txt` there. The [general pack](../packs/psys-pack-general/scenarios/) holds the current ones. An ID belongs to one pack only.
See [Scenario review](README.md#scenario-review) for what a pull request that adds or changes one shows.

A definition says what a person gets, what a run asks for and what it may do. The procedure stays in the
[playbook](workflows/) and the [kit](KITS.md) it names. It holds no script, account, secret, schedule, approval or
run result, and a host refuses an unknown field.

Review free text for personal data, local paths, host names and tokens before publication. Format checks cannot establish that an example is fictional or that a handoff site is official.

| Field | Holds |
| --- | --- |
| `id` | Up to 64 lowercase ASCII letters and digits in words joined by `-`, the same as the file name. It stays when the name changes. |
| `version` | A whole number from 1, raised with every change of the file. |
| `category` | `travel`, `daily_life`, `shopping` or `work`, for browsing only. |
| `name`, `summary` | One line each, in `ko` and `en`. All display lines have 1 to 200 characters without control characters or surrounding whitespace. |
| `search_words` | At least one in `ko` and in `en`. |
| `inputs` | What a run asks for: `key`, `type`, `label`, `required` and the constraints of the type below. |
| `playbook` | `how` and optionally `what`, keys of [`index.yaml`](workflows/index.yaml). |
| `kits` | Kinds of work with a folder in [a pack](KITS.md). Empty when the conversation finishes the work. |
| `connections` | Services the person must have connected: `calendar`, `discord`, `mail`, `slack`. |
| `effects` | `reads` (`given_documents`, `public_web`), `changes_source`, `writes`, `delivers`, `charges`. Declare the union of kit writes. Set `delivers` for any write or outbound host and `charges` for any kit with paid tools. Include `given_documents` exactly when there is a document input. `changes_source` is `false` when no kit writes; when one does, the reviewer judges whether it changes what the person handed over. |
| `modes` | One or more of `once`, `recurring`, `conditional`. |
| `availability` | `status: runnable`, or `status: example_only` with a `reason`. |
| `steps` | `by` (`agent` is the worker, `person` the human) and `text`, one line each. |
| `result` | An invented example: `synthetic: true` and `text`. |
| `handoff` | Where the person takes over: `text`, and an official https `url` when there is one. |

| Input type | Constraints |
| --- | --- |
| `text` | `max_length` in characters, from 1 |
| `number` | `unit` (`krw`, `pieces`), `min`, `max`, each below 100000000: nine digits in a row read as an account number |
| `date`, `time_window` | none |
| `document` | `accepts` (`pasted_text`, `text_file`): a conversation reads no other file's content. All text in one message shares 4,000 characters, so a runnable entry that takes `pasted_text` includes `4,000` or `4000` in both languages of one step |

Any input may name another of its type in `differs_from`. No list names one value twice.

To remove a scenario, delete its file and add its ID to the `retired.txt` of its pack. To bring one back, give it a new ID.
`scripts/ci/check_scenarios.py` compares IDs and versions with the base commit, and refuses a file in a `scenarios/` folder
that is neither `<id>.yaml` nor `retired.txt`.
