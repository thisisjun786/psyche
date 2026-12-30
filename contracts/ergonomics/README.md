# Coding ergonomics samples

> [Shared contracts](../README.md) · [Decision 0010](../../docs/decisions/0010-protect-the-act-not-the-tool.md)

Ordinary work that no safety rule may block, change or ask about, and the few commands that must still ask.
Every sample was written for this repository. The commands are only read, never run.

| File | What must hold |
| --- | --- |
| `everyday.txt` | One shell command per line. In coding mode each runs without a question. |
| `wipes.txt` | One shell command per line. In coding mode each waits for the person's answer. |
| `text/` | Code and everyday text. A session reads and writes each file back byte for byte. |
| `retired.txt` | Samples that were removed on purpose, each with its reason. |

`crates/kit/tests/ergonomics.rs` and `apps/psyche-core/tests/ergonomics.rs` prove it.

## Change a sample

Add a line or a file when real use shows a false block, a changed value or a needless question.
Then fix the rule, not the sample.

`scripts/ci/check_ergonomics.py` compares each line with the base commit. A line that is changed or removed needs
an entry in `retired.txt`, with a tab between the file, the line and the reason:

```text
everyday.txt	the exact command	why it no longer belongs here
```

Put `*` in place of the line to retire a whole file. Reordering lines, changing indentation and adding samples need
no entry. The lines of `wipes.txt` belong to the floor of decision 0010, so only the owner retires one.
