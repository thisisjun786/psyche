# Repository scripts

Scripts for CI, releases and local development. Their tests are in [tests/ci](../tests/ci/). The [CI workflow](../.github/workflows/ci.yml) shows which scripts run today.

## Where to look

| Task | Path |
| --- | --- |
| Find a check | `scripts/ci/check_*` and the `Checks` job in `.github/workflows/ci.yml` |
| Check the base of a pull request | `scripts/ci/main_gate.py` |
| Read SQL or Rust for the domain boundary check | `scripts/ci/domain_sql.py`, `scripts/ci/domain_rust.py` |
| Check licences and notices | `scripts/ci/check_ported_notices.py` |
| Pack Psyche, or add a product's parts | [scripts/release](release/README.md) |
| Watch for PostgreSQL security updates | `scripts/ci/postgres_minor.py` |
| Check migration numbers and data changes | `scripts/ci/check_migration_numbers.py`, `scripts/ci/check_migration_data.py` |
| List local checks for a change | `scripts/dev/verify_plan.py` |
| Reserve ports for several worktrees | `scripts/dev/worktree_registry.py` |

## Conventions

- Give a new check a step in `Checks`, a test in `tests/ci/` and a mention in [ci.md](../docs/development/ci.md).
- Let tests run a check on a small tree by accepting `--root` or `--repo`. Say how to fix the problem in the error message.
- Run scripts that import `scripts.ci` as modules from the root, as the workflow does for `python3 -m scripts.ci.main_gate`.
- Keep Rust versions in `rust-toolchain.toml`. `scripts/ci/check_rust_toolchain_pin.sh` enforces the pin.
- Do not add a domain crossing to `.github/domain-boundary-allowlist.txt` to pass. When you remove one, run `python3 scripts/ci/check_domain_boundaries.py --shrink`.

## Local checks

From the repository root, `python3 scripts/dev/verify_plan.py` prints a partial plan. It omits Rust tests. For the script suite, use the pytest invocation in the `Tests of the scripts` step with `pytest` and `ruamel.yaml` installed. [What does not run yet](../docs/development/not-running-yet.md) explains the exclusions.
