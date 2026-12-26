# World engine (Cradle)

This folder has no code yet. The World records inherited from LINA remain in [`core/src/world/`](../core/src/world/).

The world engine will advance the simulated world and propose shared events. If two agents meet in a cafe, the world engine describes the meeting. The cognition engine decides what it means to each agent.

The core checks and commits the event. An event in World grants no real-world permission. Turning World off leaves identity, permissions and work available.

[How the engines share responsibility](../docs/decisions/0034-psyche-proposes-core-commits.md)
