# CI

One workflow, `.github/workflows/ci.yml`, on every pull request and every push to `main`. What it leaves out, and why, is in [not-running-yet.md](not-running-yet.md).

| Job | What it does |
| --- | --- |
| **Checks** | The scripts in `scripts/ci/` that can run here, and their tests |
| **Rust** | Format, Clippy and tests of the crates named in `Cargo.toml` |
| **Toolbox** | Tests of the skills |

A running push ends, and of the waiting ones only the newest stays.

## The crates

`Cargo.toml` names the crates that build alone. `core/` is here with its history and stands under `exclude`. `agent-runtime/` is a workspace of its own. LINA's `services/` are not here.

## Nothing of LINA comes back

`check_psyche_alone.py` fails when a file names a path in one of LINA's folders that this repository does not have. What came along is in `.github/psyche-crossings.txt`. The list only shrinks: run the script with `--shrink` when a crossing is gone. Deleting a file of `core/` turns the places that name it into crossings, so clean them in the same change.

## No secret and no personal data

`check_personal_data.py` reads the lines a pull request adds. It looks for home folders, host names, addresses, accounts, private keys and the tokens of common services, and for the names in the secret `PERSONAL_DATA_NAMES`. It prints the place, never the value. A pull request from a fork gets no secret, so names are not checked there.
