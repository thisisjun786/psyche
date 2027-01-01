# The general pack

> [Themis](../../method/README.md)

Skills, work kits and scenarios for work that is not programming: research, web pages and desktop apps, images, recordings and everyday comparisons. A product that wants them writes one line in its [`product.yaml`](../../contract/README.md):

```yaml
packs: [general]
```

Its core links this crate and hands [`PACK`](src/lib.rs) to `psys_method::pack::Packs::choose`. Choosing the pack adds methods only. It grants no tool and changes no approval.

| Folder | What the program carries |
| --- | --- |
| [`skills/`](skills/) | `factchk` stands in the catalog. A person can also ask by name for `research-report`, `sourcechk`, `browser-work`, `browser-record` and `computer-work`. |
| [`kits/`](kits/) | `browser` and `research` open in a conversation or a run of their own. `image`, `timetable` and `transcribe` are manifests for a host that runs workers. |
| [`scenarios/`](scenarios/) | Three definitions, read with `Packs::scenarios`. Reading one turns nothing on. |
| [`reviews/`](reviews/) | Why each outside service is on or off |

The remaining skills, such as `transcribe` and `report-document`, are for hosts that read skill folders. They ship in this package as files. To code as well, add the [coding pack](../psys-pack-coding/README.md).

Some skills come from other projects. [NOTICES.md](NOTICES.md) has their licences. The [Themis rules](../../method/AGENTS.md) say how to add or change one.

```sh
cargo test --locked -p psys-pack-general
```
