# 0001. Originals are kept, and the model tidies up with plain deletion tools

**Accepted** · Rewritten 2027-01-01 · [Decision index](README.md)

## The choice

In spring a person tells an agent about a failed audition. In autumn they say, "Forget what I told you about the audition." What has to happen?

The agent understands the request from the conversation, finds what it is about and deletes it. It has plain tools that delete rows from the database: messages, memories, notes, moods. It decides with judgment what belongs to the request, as a good assistant would, and says what it did. **That is enough.** The goal is that the audition no longer comes up, at a practical level.

**No machinery stands behind the request.** Psyche does not have to follow every `made_from` link, or to erase every copy, derived memory, embedding, learned database and backup. A restore does not have to delete again what was deleted after the backup was made.

**Everything else is kept, for as long as possible.** Originals have no expiry date. Nothing is deleted, shortened or left out of a backup because it might be private. A conversation from years ago is what makes an agent understand a person today.

**How much is kept is a question of disk space only.**

1. PostgreSQL compresses large values by itself (TOAST), and large attachments are stored apart from the tables. This is the default, and usually all that is needed.
2. Only when a disk is really filling up are old originals moved to a compressed archive and temporary logs cleared.

## Alternatives

**Erase the original and everything made from it, in every store and backup.** This was the earlier choice. It sounds thorough. Every new feature then had to carry links, hooks and a restore step for it, the work grew with each store, and a small request could take away memories the person still wanted.

**Delete originals after a fixed time, such as 30 days.** Storage would stay small. The agent would lose the past that it was built to remember, for a worry the owner did not raise.

**Offer no deletion.** It is the simplest. But a person who asks an agent to drop something expects it to be able to.

## Consequences

Something that was deleted can still be in an old backup or a log, and can return when that backup is restored. The person can ask again, and the agent deletes it again. An agent does not claim more than it did: it says what it deleted, not that every trace is gone.

`made_from` stays, because it answers where a memory came from and lets a view be built again. It is no longer a duty to delete.

Settings and understanding that came later stay, and so do events in World, unless the person asks for them to go as well.

**The tool empties a line and keeps its place.** In a conversation, `delete_messages` removes the text and files of a message in every fork and leaves the line, its number and its time. Summaries, a resumed session and receipts depend on that order, so taking the line out would break what the person did not ask to delete. Before memory quotes an original, one lookup compares the ID and revision of every source, so a deleted line is never quoted again. A sentence that a summary or memory wrote in its own words can stay.

**A restore brings conversations back as they were.** `psyche_session` returns to the moment of the backup, including what was deleted later.

**Part of today's code is stricter than this record.** The older request "Forget message N" still follows `made_from` in the engine records, and a restore applies those withdrawals to the ledger again. That code and its tests may stay while they are in nobody's way. New work does not have to support or extend them, and removing them needs no further decision.

A later change must not bring back automatic expiry, a duty to delete in cascade or a backup that leaves records out, unless the owner asks for it.
