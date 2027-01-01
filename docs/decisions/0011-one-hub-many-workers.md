# 0011. Psyche runs on several servers through one hub and outbound workers

**Accepted, partly built** · 2027-01-01 · [Decision index](README.md) · Partially supersedes [0006](0006-lina-is-built-on-psyche.md) · Amended by [0013](0013-twelve-modules-three-axes-four-layers.md)

The hub and its workers are now the module Phoebe, messengers and mail are Tethys, Git sync and merging are part of the Core Slot, and RIYA is called Rhea.

## The choice

A developer starts Psyche on a laptop. A month later they add a build server and a machine with a graphics card, and close the laptop at night. Who connects the three?

Psyche does. **Psyche is a multi-server agent system. It starts on one computer and grows when a worker server is attached.** Record 0006 gave the joining of computers to the product. Every product would then write the same registration, assignment and stop again, so its own question now gives the answer: another product needs them unchanged.

**One hub decides, and workers carry out.** The hub keeps the durable journal, approvals, stops and [Rhea](../../model-gateway/README.md). A worker opens the connection to the hub, needs no inbound port, and returns its results as proposals. On a single computer, hub and worker are the same machine and nothing has to be configured.

**Only a machine that someone designates as a worker takes part.** Psyche does not sort machines into personal computers and servers. A laptop can be a worker, and a server that nobody designated is left alone.

## Who owns what

| Psyche | The product |
| --- | --- |
| Registering workers, their keys and the roster of them | Accounts, teams and sign-in |
| Assigning a job to one worker, moving it and stopping it | What a goal means, always-on work and final acceptance |
| Placement by the labels a job `needs` or by the one computer that `NewJob.node` names, load, isolated slots and moving code, files and state | Agent roles, personas and who gets which work |
| Git sync, reading CI results and merging | What a project's work is for |
| Model calls for workers | Which models and accounts may be used |
| A clock that wakes work on time | What a routine means and when it should run |
| A contract for outside messengers and mail, with proof of delivery, and reading messages in without sending (Tethys) | Which messengers exist, and what is said there |
| Seeing and operating screens, and storing what was captured (Theia, Mnemosyne) | The signed app, the consent screen and whether capture is on |
| Carrying an approval request to a person and the answer back | The screen where the person answers, and push |

The personal vault, web, glasses and phone apps, signed desktop helpers, mini tools, remote display and settings history also stay with the product. The library for capture moved to Psyche with [0013](0013-twelve-modules-three-axes-four-layers.md#in-kept-used). The [design map](../../.design-map/map.json) holds the mechanisms and their tests.

## What holds on every machine

- **Psyche proposes, the core commits** ([0005](0005-psyche-proposes-core-commits.md)). A worker never commits a record or approves its own act.
- **A job has one holder.** When a lease ends and the job moves, the hub refuses a late result from the earlier holder as the job's result. It is kept to compare, because an outside act may have happened ([0004](0004-check-before-retry.md)).
- **Stop means ended.** A worker that cannot be reached is shown as stopping until its end is confirmed.
- **Model access stays private.** Workers reach Rhea over a private network, such as a LAN or Tailscale, and never over the public internet. Each holds a short-lived token of its own. Provider keys and sign-ins stay on the hub, and the core still chooses the model and the account. A subscription serves only the workers of the person who owns it.
- **Attaching a worker adds no prompt and no block** ([0010](0010-protect-the-act-not-the-tool.md)). The outbound network gate for a task is off until an owner turns it on.
- **Every core gets the same parts.** What several products can use lives under `crates/`, which never depends on `apps/psyche-core/` ([0009](0009-agpl-dual-license-and-cla.md)).

## Alternatives

**Leave the node in LINA.** Psyche would stay smaller. A second product would build its own, and the two would differ in how they stop work and refuse late results.

**Let machines agree among themselves without a hub.** No single machine could then take the system down. But approvals, stops and spending each need one place that decides, and a person with three machines would have to run a consensus system.

**Let the hub connect to its workers.** Each worker would need an open port, which home networks and laptops rarely allow.

**Copy the provider sign-ins to every worker.** A worker could then call a model without the hub. One lost machine would expose every account, and nobody could total what was used.

## Consequences

This record replaces two parts of 0006: the rows that give several computers, schedules and messengers wholly to the product, and the rule that the node stays whole in LINA. The five duties of a core, the outlets and the safety rules stand. LINA uses the shared worker system and keeps no node implementation of its own.

The hub is a single point of failure. While it is away, a worker finishes what it holds, keeps the result and delivers it on return. It starts nothing new, and an act that needs a decision waits.

The roster, keys, outbound connection, assignment, redelivery and stop are built in [`psys-fleet`](../../crates/fleet/README.md), and model access for workers in [`psys-model-relay`](../../crates/model-relay/README.md). `psyche fleet serve` answers both at one address, and one invitation gives a worker both. The clock, the contract for messengers and mail with its proof of delivery, and the approval relay are in [`crates/backend/`](../../crates/backend/README.md). Placement by load, slots and moving code, files and state are built as shared parts in [`crates/contract/`](../../crates/contract/README.md), [`crates/kit/`](../../crates/kit/README.md) and [`crates/storage/`](../../crates/storage/README.md), but the hub does not use them yet.

`0.0.1` covers work that a person assigns to a named worker, and joining the hub with the model relay. Automatic placement by the hub and carrying approvals from real remote workers come first in `0.0.2`.

Phone pairing, automatic repair of workers, a spending limit for paid tools, lending a signed-in browser profile and previewing a remote screen wait for a later version.

A later change must not make a second machine necessary, must not let a worker commit or approve, must not open the model proxy to the public internet, and must not move a product's goals, roles or screens into Psyche.
