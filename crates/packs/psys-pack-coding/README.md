# The coding pack

> [Themis](../../method/README.md)

Skills and work kits for building, checking and running software. A product that wants them writes one line in its [`product.yaml`](../../contract/README.md):

```yaml
packs: [coding]
```

Its core links this crate and hands [`PACK`](src/lib.rs) to `psys_method::pack::Packs::choose`. Choosing the pack adds methods only. It grants no tool and changes no approval.

| Folder | What the program carries |
| --- | --- |
| [`skills/`](skills/) | `aim` and `tdd` stand in the catalog. A person can also ask by name for the doors `dw`, `du`, `dg` and `dc`, for `devkit` with its 19 playbooks and for shorter pages such as `cook`, `verdict` and `redteam`. [`src/lib.rs`](src/lib.rs) lists them all. |
| [`kits/`](kits/) | `code` and `operations` open in a conversation or a run of their own. `design-map` offers `design-dialogue`. |

`tdd` also brings its [steps](skills/tdd/steps.yaml), so a goal can go through them with evidence for each.

The other skills, such as the principles and `follow-playbook`, are for hosts that read skill folders. They ship in this package as files.

This pack has no scenario yet. The [general pack](../psys-pack-general/README.md) has three.

Some skills come from other projects. [NOTICES.md](NOTICES.md) has their licences. The [Themis rules](../../method/AGENTS.md) say how to add or change one.

```sh
cargo test --locked -p psys-pack-coding
```
