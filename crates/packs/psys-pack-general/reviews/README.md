# Service reviews

> [The general pack](../README.md)

Keep one record for each proposed action on an outside service. These reviews document inherited host integrations. A record holds what [Evidence for each service](../../../method/README.md#evidence-for-each-service) asks for. A review grants no access. The host decides what runs within the limits of the [manifest](../../../method/KITS.md#the-manifest).

| Record | Action | Status |
| --- | --- | --- |
| [korail-timetable](korail-timetable.md) | Read planned KTX trains from KORAIL's published workbook | Unavailable: `permission_unconfirmed` |
| [seoul-subway-arrival](seoul-subway-arrival.md) | Ask for the next trains at a station | Disabled: `recipient_unverified` |
| [express-bus](express-bus.md) | Compare express bus departures and fares | Disabled: `exceeds_lookup` |

## Rules

- Review one action at a time. A service with a lookup and a booking gets two records.
- Every row needs an answer. Write **Unconfirmed** with what is missing when an official page does not settle it. Never fill a gap with a guess, and never read silence as permission.
- An action is on only when every row is settled, its tests pass, and its results agree with real data the terms allow. Synthetic results alone keep it off.
- Name the reason it is off with a short code in `snake_case`. A kit that exists carries the same code in `unavailable`.
- Quote terms in their own language with the address and the day they were read.
- Upstream files are read as data at a pinned commit. Never run, install or update them from a review or at runtime.

## Format

Copy this into `<service>.md`.

```markdown
# <Service>: <one action>

**Status:** <On | Unavailable | Disabled>: `<code>`. <One sentence on what would change it.>
**Reviewed:** <date>

## Source and licence

| Question | Finding |
| --- | --- |
| Upstream and commit | |
| Files read | |
| Dependencies and versions | |
| Licence, and parts under another licence | |
| Change history | |
| What the integration reuses | |
| Official data source | |
| Upstream's own limit on use | |
| Terms of the data and permitted use | |

## Data and control

| Question | Finding |
| --- | --- |
| Recipients and the fields each receives | |
| Proxy | |
| Personal data, retention and masking | |
| Authentication | |
| Cost | |
| Approval | |
| Behaviour on failure | |
| Behaviour when access is revoked | |

## Guide compared with the real procedure

## Tests and real data

## Open questions
```
