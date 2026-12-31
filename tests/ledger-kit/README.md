<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Ledger verification kit

This kit checks how a memory ledger answers questions after evidence is
withdrawn. It loads the same synthetic dataset, `h`, into two durable
journals called seats. One uses files and the other uses PostgreSQL.
Both feed the PostgreSQL read model (`PgView`). The kit asks 22 questions
across 1,611 cases through public APIs and checks that rebuilding the view
from each journal preserves every ordered answer.

Both seats produced the same results after direct and derived redraw.
The kit scores Q12 and Q20 under two sets of rules.

| Measure | Product inputs | Translated to h's rules |
| --- | ---: | ---: |
| Q12, permanent loss after a hypothetical withdrawal | 77/99 | 99/99 |
| Q20, fused ranking using shared votes | 24/60 | 60/60 |

The product can redraw a claim from surviving evidence, while `h` requires
every parent to survive. For Q20 the kit excludes imported concept hierarchy
rows from both rankings. The product's `shared` votes include matches on
concept labels. The `h` translation counts only shared entities. Counting
concept labels is a difference in rules, not a product defect.

The kit fuses both rankings itself. It orders claims by descending votes
and then by fixture ID, takes the first 20 and combines them with the
20 semantic hits. Each list contributes `1 / (60 + rank)` starting at
rank one. The top ten scores win, with lower fixture IDs first on ties.

Under the dataset's rules **1,603/1,611** answers are correct (8 wrong).
Substituting only the product's Q12 preview gives **1,581/1,611** (30 wrong)
and still uses the translated Q20 ranking. Neither is a raw product total.
Four missing comparisons in Q5 and four incomplete source histories in Q10
matched before withdrawal and count as wrong afterward in both totals.

## Run both seats

Use Linux with Bash, Docker and Python 3.10 or newer. The `h` fixture
is supplied separately. The build needs access to the container images
and locked Rust dependencies.

Set `H_DATA` to the fixture directory and `H_OUTPUT` to a directory that
does not yet exist under an existing parent. Run from the repository root.

```sh
bash tests/ledger-kit/check-h.sh "$H_DATA" "$H_OUTPUT"
```

The launcher checks the inputs, then builds and runs each configuration
in turn. Each database accepts connections over a
private socket. The PostgreSQL seat and view share a database, with the
journal in `psyche_seat` and the projection in `psyche_atropos`.

### Fixture files

The verifier checks all five input hashes against [verify.py](verify.py).
Another dataset with the same shape will fail this check.

| File | Contents |
| --- | --- |
| `data.jsonl` | Sources, entities, concepts, claims and withdrawals in commit order |
| `params.json` | Reference day and ordered cases for Q1 through Q22 |
| `answers.json` | Expected answer for each case in the same order |
| `vec.f32` | Claim vectors indexed by claim ID |
| `qvec.f32` | Query vectors indexed by the probe number in the parameters |

Each vector contains 384 little-endian 32-bit floats. The adapter converts
fixture days to milliseconds. It maps journal sequences back to fixture
IDs before sorting unordered results and preserves chronological and ranked
orders where the question specifies them.

### Settings

Export any overrides before running the command. The resource limits
apply separately to each database and client container. The Rust builder
has a separate limit of two CPUs and 4 GiB of memory.

| Variable | Default | Controls |
| --- | --- | --- |
| `DB_CPUS` | `4` | CPU quota |
| `DB_MEMORY` | `1g` | Memory limit |
| `DB_SHM` | `1g` | Shared memory size |
| `DB_BUFFERS` | `256MB` | PostgreSQL shared buffers |
| `DB_WORK` | `16MB` | Work memory |
| `DB_MAINTENANCE` | `128MB` | Maintenance work memory |
| `DB_WORKERS` | `2` | Maximum parallel workers and workers per gather |

## Interpret the result

Exit zero means the run reproduced the accepted results, including
these mismatches. A new error, a changed answer with the same score,
or a previously wrong answer becoming correct all fail the comparison.
Inspect the changed cases before deciding whether the implementation or
the reference result needs attention.

* A setup, build or input failure prevents a valid comparison. Check
  the launcher output, the seat logs and the fixture hashes.
* A pre-withdrawal failure means at least one of the eight cases already
  differs before withdrawal. Treat that as a defect.
* A rebuild failure means replay did not reproduce a stage's answers.
  The verifier also checks the withdrawal order, product preview lists,
  all three ordered reports and the generated case table for both seats.

Start with `summary.txt` and `exceptions.md` in the output directory.
`expectations.json` pairs independently calculated pre-withdrawal answers
with the stored answers. The `file` and `postgres` directories hold the
database settings, request manifests, raw logs and JSON reports. Compare
`initial.json` with `rebuild.json`, `redraw.json` with `redraw-rebuild.json`,
and `derived.json` with `derived-rebuild.json`.

`Q12.product` and `Q20.product` contain the scores and ordered answers
using the product preview and the original vote counts, respectively.
For both questions `answers`, `correct` and `wrong` use the dataset's rules.
`PREVIEW` preserves the original `fall` and `redraw` lists. `BEFORE`
and `WITHDRAW` record the eight initial reads and each withdrawal's
effects. `ROOTS` records source ancestry. `SHARED` records the semantic
seeds, original votes and excluded hierarchy rows for each probe.

## Individual runs and fault checks

For a single seat in an allocated Docker environment, run
`bash tests/ledger-kit/run.sh "$H_DATA" "$H_OUTPUT" file` or replace
`file` with `postgres`. The driver builds from the lockfile in a temporary
target. `KIT_BINARY` can select a matching prebuilt Linux executable.

The individual driver defaults to 100 writer and 100 database server
interruptions on fresh journals. It requires acknowledged writes to
survive, permits an unacknowledged batch to be complete or absent, and
retries only missing batches. Server interruptions target projection
publication for the file seat and journal publication for the PostgreSQL
seat. `events.log` must show signal 9 followed by exit 137 without an
intervening stop or out-of-memory event. The driver compares `writer.json`
and `server.json` with the initial report.

`REDRAW=1` replaces these interruption phases with direct and derived
redraw. `PREPARE_READS=1` writes the inspection inputs. `CHECK_H=1`
records the pre-withdrawal audit. The two-seat command enables all
three options and runs the reference verifier. The individual driver
alone checks consistency without comparing the reference answers.
