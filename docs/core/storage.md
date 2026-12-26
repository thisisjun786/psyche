# Storage, backups, and consistency checks

> [Mnemosyne](../../crates/storage/README.md) builds the store and [large-file backend](../../crates/storage/src/large_files.rs). The [core CLI](../../core/src/cli.rs) references the backup, restore and check sources, but its [binary entry point is missing](../development/not-running-yet.md#mnemosyne). The `lina-core` commands, settings and recovery behavior below document the inherited integration. Psyche has no standalone server or Forge.

`lina-core` owns placement across three stores: the PostgreSQL database ([docs/store.md](../store.md)), the Forge, and the large-file store. Local `LINA_HOME` folders (`$LINA_HOME/artifacts/`, `$LINA_HOME/desk/inbox/`, `$LINA_HOME/forge/`, `$LINA_HOME/scratch/`, `$LINA_HOME/tool-results/`, `$LINA_HOME/work/`) are caches and staging only, never source of truth. The one exception is `$LINA_HOME/large-files/`, which holds the built-in large-file store.

## Addresses at startup

`lina-core serve` reads the database address from its environment and the other two addresses from command-line flags. Moving a store changes its address. Pointers and run records stay the same.

| Store | Setting | What `serve` reports today if omitted |
| --- | --- | --- |
| PostgreSQL | `LINA_STORE_DSN` | `LINA_STORE_DSN must be set`. Startup stops. |
| Forge | `--forge <git url with {repo}>` | `no --forge: the files of runs stay staged and the Desk answers 502 forge_error`. Startup continues. |
| Large files | `--large-files <S3 endpoint>/<bucket>` | `no --large-files: large files are kept in <LINA_HOME>/large-files`. Startup continues with the built-in store. |

A core with no `--large-files` keeps large files on its own disk and needs no storage credentials. With S3 enabled, only the core holds the key. It reads `LINA_LARGE_FILES_KEY_ID` and `LINA_LARGE_FILES_SECRET` from the environment. A missing or empty required variable stops startup with `<name> must be set`. `--large-files-region` defaults to `us-east-1`.

The core signs path-style S3 URLs for nodes. If the app cannot reach the primary endpoint or needs HTTPS, set `--large-files-app <url>/<bucket>` to a reachable HTTPS address for the same store. The core signs the app's uploads and downloads for that address. Without the override it signs for the primary address.

The same pointer and size rules apply to both backends. The built-in store ignores `--large-files-app` and `--large-files-region`, because its addresses are paths on the core.

### Large-file threshold

`--large-files-threshold <bytes>` sets the largest file the core takes as it is. A larger file goes to the large-file store and Git holds its pointer. The default is `8388608` (8 MiB). The value is a whole number of bytes from `1048576` (1 MiB) to `14680064` (14 MiB), and any other value stops startup with a line that names it.

- **Upper bound.** A talk message carries its images and files in base64, at most 20 MiB together (`input::MAX_BYTES`). Base64 makes bytes a third longer, so a file of 15 MiB would fill that limit alone and leave no room for the `data:` prefix of a picture. Above 15 MiB, a file would be too long for a message and too small for the store. 14 MiB is the largest whole MiB that always fits.
- **Lower bound.** The core never reads the bytes of a stored file. The `open` tool, kit checks and the model's view of a picture work only on files below the threshold. 1 MiB stays above the result of a run (64 KiB), the content of an act (64 KiB) and a run's progress (128 KiB). A resume checkpoint does not follow the threshold: its journal has its own limit of 32 MiB.

A new value applies to new uploads only. Files that are already saved stay as they are: a blob above a lowered threshold still reads as bytes, and a pointer below a raised one still reads from the store. A talk message that names a stored file by its sha256 and size is checked against the current value: after a raise, a stored file at or below the new threshold is refused with `400 invalid_file`, and the client has to send its bytes in the message instead.

## Current storage layout

- **Forge.** The inherited backup format uses one Git repository per Desk area, `inbox` for unsorted files and `brain` for Markdown knowledge. A file version is its Git blob ID. The [integrity check](../../crates/storage/src/cli/storage_check.rs) compares stored commits with repository history.
- **Restoring Brain.** Restoring a repository by hand can bring back pages and lines forgotten since the backup. The database may already mark them forgotten. Use the [restore procedure](#lina-core-storage-restore) to replay withdrawals.
- **Large-file store.** The object key is the SHA-256 of the bytes. Desk, runs, and talk share one bucket. Brain uses a second bucket so forgetting a Brain file cannot remove an identical Desk file. On S3 the buckets are `<bucket>` and `<bucket>-brain`. In the built-in store they are the folders `$LINA_HOME/large-files/files/` and `$LINA_HOME/large-files/brain/`, with one file per hash. A third folder, `$LINA_HOME/large-files/partial/`, holds the bytes of an upload until the core has checked them. [Pointers and transfers](#pointers-and-transfers) use the same hash across stores.
- **Staging and caches.** `$LINA_HOME/artifacts/` caps at 4 GiB (`507 staging_full`). A staged file is compared with its SHA-256 on each read: one that changed is not committed, not handed to a run or a check, and answers `500 changed_artifact`. `lina-core storage check` looks only whether the file is there. The core clears temporary `$LINA_HOME/forge/` clones on startup. The daily sweep (`core/src/application/upkeep/removal.rs`) prunes rejected staging files after 7 days and `$LINA_HOME/scratch/`, `$LINA_HOME/tool-results/`, and `$LINA_HOME/work/` after 30 days. An hourly sweep (`ENGINE_SESSIONS_EVERY`) removes each [session file](engine.md#process-isolation-and-lina-entry) under `$LINA_HOME/engine/sessions/` at the first check a day or more after its last write (`ENGINE_SESSIONS_FOR`), so a file stays at most 25 hours. Both log each removal. The [local folder list](README.md#storage) also covers the Desk and status caches and the separate [retention settings for undo copies](permissions.md#decision-rows) (30 days and 20 GiB by default).

## Pointers and transfers

Size alone determines placement on a new upload. Desk, run and talk uploads through the core are each limited to the [large-file threshold](#large-file-threshold), 8 MiB by default. Larger files up to 5 GiB use signed transfers. The core refuses larger uploads with `413 too_large`. The database records the hash and byte count. Git stores a LINA pointer because the core already verifies objects and issues URLs without a Git LFS server or client filters.

For example, 9,000,000 zero bytes produce this Git blob.

```text
lina-large-file 1
sha256 177ffe9ef4bc54e6880afccabfbdb0273a15b89c0e663eabeeb8e9cda211f21f
size 9000000
```

Each line ends in LF, including the last. The digest has 64 lowercase hex digits. The size is unsigned decimal bytes without leading zeros. Only the core writes this format. It rejects a literal pointer submitted as file content.

A core released before the built-in store took files of up to 64 MiB into Git when it had no `--large-files`. Those blobs and their commit IDs stay intact. Reads recognize pointers by the exact format, regardless of the current threshold. An old 12 MiB blob still reads as bytes. Restoring that version copies the blob into a new commit. Uploading a new 12 MiB version writes a pointer and leaves the old commit readable.

### External transfers

1. The caller sends the hash and size to the core. If the object is missing, `202` supplies a signed `PUT` URL, required headers, and expiry. Signed `PUT` and `GET` URLs last one hour.
2. The caller uploads directly to S3 with `x-amz-checksum-sha256` and repeats the request to the core. For an existing object the caller skips the upload.
3. The core checks `Content-Length` and the SHA-256 checksum with `HEAD` and `x-amz-checksum-mode: ENABLED`. Only a match allows the reference. The core never downloads the payload to verify it.

### Built-in transfers

The caller makes the same two requests as for an external store. Only the address differs.

1. The caller sends the hash and size to the core. If the object is missing, `202` supplies a signed `PUT` address, an empty header list, and the expiry.
2. The address is a path on the core: `/api/lina/large-files/<files|brain>/<sha256>?expires=<unix seconds>&size=<bytes>&signature=<hex>`. The caller sends the bytes to that path on the core that it already uses, then repeats the first request.
3. The core streams the body into `$LINA_HOME/large-files/partial/` and computes the SHA-256 as the bytes arrive. Only a body with the signed size and hash is renamed into its bucket. The core syncs the file and the folders that name it to disk before it answers `204`, and again before it records a reference to an object it already holds, so an acknowledged upload and a recorded reference survive a power loss. Any other body gets `422 hash_mismatch`. A connection that drops leaves no object. In both cases the core removes the partial bytes, and the same address accepts a retry until it expires.
4. A reference requires the object under its hash with the requested size. Because the store keeps only bytes that the core hashed, the core does not read the object again.

A download address has the same shape, with `type=<media type>` in place of `size`. The core answers a `GET` with the bytes and that media type, and it answers one `Range: bytes=` request with `206`. The response carries `X-Content-Type-Options: nosniff` and `Content-Security-Policy: sandbox`, so a browser that opens the address runs nothing from the file.

The signature is an HMAC-SHA-256 over its [domain string](crypto.md#domain-strings), the method, the bucket, the hash, and the rest of the query. It is the only credential. The paths sit outside the session-token and node-token checks, and a client sends no core token to them or to an external store. The core answers `403 address_refused` to an address that it did not sign for that request, such as a `GET` address used for a `PUT`, or a changed bucket, hash, size, type, or expiry. It answers `403 address_expired` after one hour. The core creates the signing key at each start and stores it nowhere, so an address from before a restart is refused. The caller asks again for a new address.

At each start the core empties `$LINA_HOME/large-files/partial/`. `LINA_HOME` must be on persistent storage for the objects to survive a restart.

### Reference cleanup

The daily sweep protects reachable Forge pointers, pending runs, and message pointers from `talk.stored_files()`. If only rejected or cancelled runs refer to an object, deletion waits seven days after both the last modification and the last such run's end. An abandoned upload with no references becomes eligible seven days after its last modification. Incomplete reference lists block deletion in the affected bucket. Incomplete Forge scans also block staging cleanup.

## Large inputs for node work

This section is the target design, except [Until originals move](#until-originals-move), which applies until then. The size limit, chunked transfer, input cache and measurements are tracked in [#2128](https://github.com/lina-system/lina/issues/2128). Today one file is limited to 5 GiB.

### Read path and input cache

One canonical store managed by the core holds the versioned originals. A node never mounts the original share. It reads a pinned version through a signed URL in one of two ways.

- **Stream** for one sequential pass.
- **Stage** for repeated or random access: copy the version into the input cache and check its hash before use.

The input cache is planned to have a path, a size cap and least-recently-used eviction. An input larger than the cap is never cached. Losing the cache loses no data.

Measure before choosing the default between the two and the limit on concurrent media runs:

- sustained read and write between the store and each node, separately, together, and with all nodes contending;
- seek latency;
- the peak bitrate of the source multiplied by the processing speed.

On 2.5 GbE, moving 50 GB one way takes at least 160 seconds.

### Output commits and conflicts

- A node writes each attempt to a new path. It never overwrites an original or an earlier attempt.
- Only the core commits an output. It verifies the output against the expected version and the current claim.
- A stale claim is rejected.
- The first commit that matches the expected version wins. A later one stays as a candidate for the owner.

### Backup unit

The store, its commits and the database pointers form one recovery point and are backed up together, as [Recovery and forgetting](#recovery-and-forgetting-design) describes. Node caches are not backed up.

### Until originals move

While an original exists only on the owner's computer:

1. Keep it where it is.
2. Run the work locally, or copy only the chosen inputs to a folder for that run and check their size and hash.
3. Return outputs as new files.
4. Delete the node's copy after the output is confirmed.

### Acceptance checks

- Two outputs for the same expected version: the first commit wins, and the second stays as a candidate.
- An output from a stale claim is rejected.
- An interrupted transfer resumes, or fails without leaving a partial input that a run can read.
- A restore succeeds with every node cache empty.

## Reads from another address

The core owns writes. A future read can use a database replica or Forge mirror. A reference identifies a row, repository and commit, or bucket and hash independently of the endpoint. If a replica lacks a requested version, the core must check the primary before reporting it missing. Verification and cleanup require authoritative reads. This design adds no replica or mirror.

## Sign-in to a Git host

`--forge` of `serve`, `storage backup` and `storage check`, and `--forge-sync` of `serve`, may name a host that asks for a sign-in. Give it as `<user>:<password>`, not percent-encoded, in `LINA_FORGE_SIGN_IN` for `--forge` and in `LINA_FORGE_SYNC_SIGN_IN` for `--forge-sync`. It counts for `http` and `https` addresses and takes the place of one in the address. A folder of this machine takes none, so the variable may stay set when you check a local copy. Over `ssh`, sign in with a key. In the server's `env` file, quote a value with a backslash, a quote or a space as systemd asks.

git gets the address without the password, and the sign-in through its environment for the host of the address only. A backup the core starts gets it the same way. So it is in no argument, log or error text, and not in the clones a backup makes. A backup adds no sign-in of its own, but the set holds the installation's `env` file, its service unit and the database as they are, with any key or sign-in in them. So keep the backup folder as closed as the `env` file.

A password in the address still works, but it stays in the command's own arguments, where every local user can read it, and the command says so. It has to be percent-encoded: an address with an `@` after its host is refused, because a `/`, `?` or `#` in a password reads as the start of the path. Write an `@` of the path as `%40`. A user name without a password is refused too, because some hosts take a token there.

Because git gets the plain address, the core user's own git settings apply to it: an entry for the host in `~/.netrc` is used before the configured sign-in, and a `url.<base>.insteadOf` rewrites the address.

## Recovery and forgetting design

**Server settings.** `backup.target` (an absolute folder on the server or a mounted disk), `backup.schedule` (`daily` or `weekly`) and `backup.keep_days` in `public.settings` say where, how often and for how long the core backs itself up ([decision](https://github.com/lina-system/lina/issues/587#issuecomment-7643965571)). A new install has no target, so it takes no backup. With a target the defaults are daily and 30 days. Set them with [`storage schedule`](#lina-core-storage-schedule) or `PATCH /api/lina/settings`.

The core (`core/src/application/upkeep/backup.rs`) looks once a minute and runs `lina-core storage backup` when one is due. A failed backup is tried again after an hour. A failure, or no good backup within twice the interval, opens one to-do that names the last good backup and the cause. The next good backup closes it. A new target that fails gets its own to-do in place of the old one. A good backup that lacks a file the store names, or a repository the last set had, opens another to-do, once for each new loss, because the earlier sets that still hold it end after 30 days. It takes the place of the one before and names everything that is still lost, up to 50, the new ones first.

The core does not write into the target by itself when the folder has none of the earlier backups, as when its disk is not mounted, or when another copy of this server, such as the one it was restored from, wrote there last. The to-do says which, and a new one takes its place when the cause changes. A backup you run by hand with `LINA_HOME` set opens the folder again. A folder that does not answer within 20 seconds, as when a network disk has gone away, counts as a failed backup, and the rest of the core goes on. A backup that is still running after one interval counts as failed too. The to-do goes to the person's agent, so a server where `person set --lina-agent` never ran gets none.

A recovery point is one backup set: the dump, the Forge bundles, the built-in large-file store, the installation files and the uploads no commit holds yet. With `--large-files` the objects stay in the external store, so keep a daily whole-store snapshot of it for 30 days and record its name with the set. Off-site copies are outside this design.

External storage needs only per-key permissions. The design works without object versioning, object lock, tags, or bucket policies. Lifecycle rules can expire objects and abort incomplete multipart uploads. Never expire live objects by age alone.

[`storage restore`](#lina-core-storage-restore) puts one set into a clean cluster and folder and opens the store last, after its contents are checked and the withdrawals made since the backup are applied.

**[Withdrawals](../../crates/storage/src/application/upkeep/withdrawals.rs).** A backup cannot know what the person forgot, excluded, left out or revoked after it was taken. `withdrawals.json` beside the sets holds what a restore needs to repeat those requests: ids, digests, the names and paths of forgotten pages, the names of the details LINA was told not to keep and when each was excluded or released, the keys of rooms and digests that name the messages and tool results a forgotten line, or a line of a forgotten page, came from, the ids of lines that a forgotten line had taken the place of, the names of tool servers taken off an agent's list, the newest spending allowance of each service and the newest limits, the names of the messengers, mailbox and calendar that are read, each with a digest of its account, and the accept modes, never the text of anything or a token. The restore ends those lines again if the backup still has them as current. The restored server reads a messenger's messages since the backup again, and the conversations and tool results that were unread at the backup. It learns nothing at all from a message or tool result that a forgotten line, or a line of a forgotten page, came from, so other facts in it are not learned either. An earlier message counts too if its line on the same page had the same words or the same topic and had already given way to a later one. The learning review writes no line from such a result, but keeps its finding. From any other message that was sent before you forgot a page, also one that arrived late, it writes nothing on that page. It knows the page by its name there: if such a message is read as being about another name, such as a full name in place of a first name, the fact is learned under that name. Revoked means paired devices and passkeys with their push addresses, Desk allowances, tool servers, sign-ins to tool servers that you ended, approvals, writes outside a task's folder that you allowed on a card, removed nodes and node tokens that a renewal replaced. An approval or an allowed write that was used after the backup counts as revoked, so the restored server asks again before it repeats the act. One you gave again after you took it back stays in force if the backup has it, but one given just while the core writes the list can be listed as ended: then the restored server asks you once more. Of an ended sign-in the list keeps the id of its grant and a counter that each sign-in raises, so a later sign-in that the backup has stays. The restored server is signed out of the others, and you sign in again there. Only its owner can read it, and only its owner can open the `.withdrawals.lock` beside it. A lock file that is there already keeps the rights it has: close it with `chmod 600`. The core updates it within seconds of a change while a target is set, within about a minute for an ended sign-in, and each backup with `LINA_HOME` updates it before it starts and after it ends. A backup without `LINA_HOME` does not write it. A target that is away at that moment gets them at the next look. A restore needs the file: without it, or with another installation's, it stops. The list has format `1`, and format `2` once it holds an exclusion or a release of one, so a program that does not know exclusions refuses it instead of passing over them.

Forgetting removes the database references and the file's reachable Brain history (#95). The rewrite also replaces the message of every commit that touched the file, and of every tag on such a commit, because it can name the file; other messages stay as they were. A rewritten commit or tag loses its signature, the last one if a tag has several; one that a tag carries in its header, for a second hash format, stays and no longer fits. Names of branches and tags stay, and so does a message made by hand that names the file in a commit that did not touch it. Refs outside `refs/heads` and `refs/tags`, which the core does not make in the Brain, are not rewritten and keep the old history. The same holds for a tag made by hand directly on a folder or a file instead of a commit: it keeps what it holds. Text that a tag made by hand carries in its header, before the blank line, stays too. The core must record the affected bucket and hashes before removing the references. It checks for remaining references in that bucket while protecting concurrent reuse. It keeps shared objects and immediately deletes each unreferenced object, skipping the seven-day wait. If enumeration or deletion fails, the request stays pending for retry. An already absent object needs no further deletion.

The same 30-day deadline covers the forgotten file in database dumps, Brain bundles, built-in backups, and external snapshots. Count from forgetting, with no extra cleanup interval. Keep these copies out of longer retention tiers. For that window, retain only the identifiers needed to replay deletions outside the set being restored. Reapply deletions since the snapshot before reopening reads.

## Implementation dependencies

The table lists technical prerequisites. Large-file deletion needs a separate implementation.

| Work | Depends on |
| --- | --- |
| Signed transfers and configurable size threshold | Implemented in [Mnemosyne](../../crates/storage/src/large_files.rs). |
| Post-restore integrity check | [Restore](../../crates/storage/src/cli/storage_restore.rs) and [check](../../crates/storage/src/cli/storage_check.rs) still depend on the excluded core. |
| Planned work to forget large-file objects and expire backup copies | Reference removal in #95 for live objects, and retention in #587 for backups. Verify the same deadline on both backends. |

## `lina-core storage backup`

```sh
lina-core storage backup <folder> --forge <git url with {repo}> [--keep <days>] [--store-container <name>]
                         [--large-files <S3 endpoint url>/<bucket>] [--large-files-region <name>]
                         [--record <name>]
```

Uses `LINA_STORE_OWNER_DSN` (`PGPASSWORD` via env, never argv) to write `<folder>/<UTC date>.partial/` atomically before renaming to `<UTC date>`:
1. `db.dump` (`pg_dump` custom format) written before Git bundles so commits match rows. With `--store-container <name>`
   the dump is taken by `docker exec <name> pg_dump` over the container's own socket, for a store that runs in Docker
   on a machine with no PostgreSQL tools. Without the flag and with no `pg_dump`
   on `PATH`, the backup stops and names the flag.
2. `<repo>.bundle` for every ref in each Desk area repo, `inbox`, and `brain`. A missing `inbox` or repository of a current goal's area
   fails the backup. Any other repository that the last set with a `manifest.json` had and that is gone is printed as
   `lost`, and the backup goes on. A `brain` that was never there is not mentioned.
3. With `LINA_HOME` set, `<folder>/<UTC date>/files/`: the installation and the person's files of `LINA_HOME` (`env` included), the default agent's `$LINA_HOME/assets/` and Markdown files directly in `LINA_HOME`, `$LINA_HOME/artifacts/` and the built-in large-file store. A file the previous set already holds is a
   hard link, once its copy there was read and is still good. A top folder or a large-file bucket that is a link to
   another disk is copied as what it leads to. Another link that leads out of these folders stays a link, and the
   backup names it, as does a Markdown file there that is a link to nothing readable. A folder in `LINA_HOME` that you gave
   an agent with `--workdir` is not in the set: `storage backup` names it, a scheduled backup does not, so copy it yourself.
   Without `LINA_HOME` the backup says that it holds the database and the repositories only.
4. `manifest.json`, last: the size and SHA-256 of every payload, every table's row count and digest, the refs of each
   repository, every role, membership with its options, grant and row-level security rule, and the settings of the roles and the database.

The dump, the counts and the reference check read one database snapshot, so a running core can be backed up. If a file the
snapshot names went away during the copy, the set is taken again, three times at most. What the store names and nothing
holds is printed as `lost`, tab, and the reference, as is `repository`, tab, and the name of a repository that is gone. The
backup still exits `0`.

A set replaces an earlier one of the same day only once it is whole and on the disk. The earlier one is
`<UTC date>.lina-replaced` for that moment, and `list` and `restore` find it there if the backup stops.

An earlier set of the same day stays when the new one lacks something it has: the `manifest.json`, a repository, an
installation file or one of the person's, or a file the store names that was not lost before. This compares names, not
contents, so a file or a repository that is still there but was changed for the worse, or that you made again empty, does
not count. The earlier set stays as `<UTC date>.1`, the next one as `.2`, and the backup prints that name and exits `0`.
That happens also when you removed the file on purpose. Restore the set with that name in place of the date. It goes when a later set of that day has all of this
again, and otherwise after the same days as every set.

Only one backup runs in a folder at a time: the command locks the folder, and a second one stops with `another backup is running`. The lock ends with its process. On a filesystem that cannot lock a folder, the command warns and continues without it. With `LINA_HOME` set it still needs a lock on a file there, for `withdrawals.json`: without one, two writers could lose a withdrawal from the list, so on a filesystem with no locks at all that backup fails. A scheduled backup that is refused because you run one by hand counts as failed and is tried again after an hour. When a second backup of the same day replaces the first, the earlier one is kept as `<UTC date>.lina-replaced` until the new one is in place and written to the disk, as far as the filesystem allows that. If the command is cut off in between, the next run puts the earlier one back.

Only the user who runs the command can open the day's folder, also when others can open `<folder>`: a dump holds the whole store without its row security. This needs a disk with Unix permissions. Use a folder that only you can write, because an account that can write there can read or replace a backup while it is made, and run commands as you. Backups made before lina#2602 keep the permissions they had. Close them with `chmod -R go-rwx <folder>/20??-??-??*`, which also follows a link with such a name.

After a successful backup, the [command](../../crates/storage/src/cli/storage_backup.rs) removes leftover `*.partial` folders and backup folders older than `--keep` (default `30` days). Even with a longer `--keep`, it prunes `db.dump` and `brain.bundle` after `30` days. The same 30 days end `<folder>/<UTC date>/files/` and `manifest.json`. This cleanup runs when the command runs. It sees only its own folder.

Run by hand or by a timer of your own, the command stores its result under the name `--record` gives, `main` without it ([stored results](#stored-results)). Give each backup folder a name of its own, or a good backup in one closes the alert of the other. A backup the core starts by its [schedule](#lina-core-storage-schedule) stores none here: `public.backup_runs` keeps it, and the core tells you of a failure by a to-do, so one failure is told once.

## `lina-core storage schedule`

```sh
lina-core storage schedule [off | <folder> [--every daily|weekly] [--keep <days>]]
```

Uses `LINA_STORE_DSN`. Without arguments it prints the schedule in one line. `off` removes the target. A server whose store
runs in Docker also needs `--store-container <name>` among the flags of `lina-core serve`.

## `lina-core storage list`

`lina-core storage list <folder>` prints one line for each set, by its day or by the name it was kept under: whether the set is whole, how many files or repositories were already lost, what it holds and when it was taken. It compares sizes and reads no contents.

## `lina-core storage withdrawals`

`lina-core storage withdrawals <folder>` updates `withdrawals.json` from the running store (`LINA_STORE_OWNER_DSN`) and the
sign-ins in its `LINA_HOME`. It needs both set, and says so when one
is not. Run it before you give up a store that still answers and has no schedule.

A backup by a newer `lina-core` of a store that is not migrated yet does not update the list. In a folder without a list,
a restore refuses that set until you migrate the store and run this command, or accept that the list is missing (below).

## `lina-core storage reapply`

`lina-core storage reapply <folder>` applies `withdrawals.json` to the database `LINA_STORE_OWNER_DSN` names, all of it or
nothing. It is for a dump that was put back in the place of the store it came from, with the files and repositories left as
they were. Reapply withdrawals before restarting the server. The
Brain repository keeps what was written since, also a page with the name of a forgotten one. Before it applies the list, it
closes the connections you had approved that were not saved yet at the backup, so the server does not make them. The command
refuses a missing or unreadable list, a list of a newer format, another installation's list, and a store whose migrations are not this
`lina-core`'s.

## `lina-core storage restore`

```sh
lina-core storage restore <folder> <date> --forge <git url with {repo}> [--store-container <name>]
                          [--large-files <S3 endpoint url>/<bucket>] [--large-files-region <name>]
                          [--missing-withdrawals accept]
```

Uses `LINA_STORE_OWNER_DSN`, `LINA_STORE_DSN` and `LINA_HOME` of the new installation. `--forge` must name a folder of this
machine. It refuses a store that is at work (turns or runs in progress, or a running core) or holds data, a `LINA_HOME` or a
repository that is already there, and a set with a missing or damaged payload or a path that leads out of its place. Then it:

1. makes the roles the cluster lacks, the app role with the password of `LINA_STORE_DSN`, and restores the dump into
   `<database>_restoring`, a name no reader opens, with the database's grants and the settings of the roles and the database;
2. compares every table's row count and digest, and every grant, rule and role membership with its options, with the
   manifest (a set of an earlier version holds no options, and the restore says so);
3. restores the repositories and files beside their places and compares refs and SHA-256 sums;
4. applies pending migrations and the withdrawals made since the backup, to the database, the Brain repository and the
   files of the sign-ins to tool servers;
5. checks every reference as `storage check` does;
6. gives the files and repositories their names, waits until they are on the disk, and renames the database last.

Without `withdrawals.json` beside it a set is refused, because nobody could tell what was withdrawn after the backup. If the
file and the old store are both gone, `--missing-withdrawals accept` opens the set all the same. **What you made LINA forget,
left out or revoked after that backup may then be back**, and the restore says so: forget it, leave it out or
revoke it again. If you told LINA after that backup not to keep a detail, it may keep it. If you told it that it may keep a
detail again, it may still refuse. Tell it again. The flag does nothing
when the file is there. A damaged file or one of another installation still stops the restore; only after you move it
away does the flag apply. The gap stays for every set from before the loss, but a list that the restored store writes later
does not name it: a second restore of such a set then gives no warning. A set from before stores had an id opens without the flag and prints the same warning.

`pg_restore` reads no dump of a newer `pg_dump`, so restore with the tools that took the dump, or newer ones: pass
`--store-container` when the backup had it.

A restore that stops half way has opened nothing. Run the same command again: it removes what the stopped one made and starts
over. It takes a place in `LINA_HOME` or among the repositories only at the end, and only one that is still free. What a
new server wrote there meanwhile stays, and the restore then refuses the folder. The restore knows its own files and folders
by their inode and time of birth, so a file or folder that took the place of one of them stays too. What is written into one
of them goes with it. On a disk that keeps no time of birth the restore leaves all it had put in place and refuses the
folder: empty it by hand.

Run one restore at a time for one `LINA_HOME`. A second one into the same cluster waits up to 5 seconds for
the first to end and is refused if it still runs, but nothing holds back one into another cluster: it can remove the files of
the first just before the first opens its store.

References that had nothing behind them at backup time are printed and do not stop it. A new one does.

The restored server keeps the backup schedule, but writes into the folder of the original only after you run
`storage backup` into it once. Do that when the original is gone. For a recovery drill, choose another folder.

A tool server you took off an agent's list after the backup is off it in the restored store, unless you had put it back on
later. The definitions and keys in `mcp.json` are files of the backup: an entry you deleted since is there again, and an agent
that still lists the name can use it, so delete it again. A connection you had approved that was not saved yet at the backup is
not made: ask for it again.

A node you removed after the backup is removed in the restored store. A node whose token you replaced after the backup is
still listed but not joined, also when it had joined again with the new token, because the backup does not know that token.
Run `lina-core node renew <name>` and join it again. A node that first joined after the backup is not in the restored store:
invite it. The runs that a removed or replaced node had in progress at the backup are queued again.

Settings are those of the day of the backup: what you changed after it is not in the restored store. The restore ends with
this list of settings to look at again:

- **Spending allowances and limits.** One you lowered or ended stays lowered, if `withdrawals.json` knows it. One you raised
  is as low as before. What was spent after the backup is not counted, so there is room again that was already used. A single
  call you approved before the backup that ran after it can run once more without a question.
- **Nodes with `--os-only`.** One you restricted with `lina-core node set` takes other work again.
- **Tool servers in `mcp.json`.** An entry you deleted is there again with its keys.
- **Messenger, mail and calendar reading by the server.** One you switched off stays off, if `withdrawals.json` knows it. One
  you switched on is off again, and one whose account or vault item you changed is switched off, so that the earlier account
  is not read.
- **Outside messages and agents.** If you set an accept mode back from `auto`, it stays back, if `withdrawals.json` knows it.
  One you raised is as low as before. A message from another agent that was already waiting for its turn at the backup still
  runs.
- **Routines and goals.** A routine you switched off or removed is on again, and a goal you stopped goes on.
  A [standing duty](../../crates/storage/postgres/migrations/0456_goals_standing_duties.sql) you paused, changed or ended is as it was at the backup.
- **Notices.** Those you switched off, or a browser you unsubscribed, are back. If a backup you ran yourself had failed and the set
  is from the good one after it, the alert of that failure is open again: run one by hand under the same `--record` name.
- **World and each agent's self refiner.** One you switched off is on again. With World on, agents can form new World events,
  moods and first messages until you switch it off, and a first message that was waiting at the backup can still go out.

If `withdrawals.json` does not hold the reading and the accept modes, the restore says so: switch them off again. Do that also
after you put a dump back by hand, before you change any other setting: the list follows the newest settings.
A newer `lina-core` that migrates such a store can write settings too, and then the list no longer knows the later ones.

What you only said goes back too. If you told LINA after the backup not to use an item of the vault any more, the restored
server does not know it: say it again. The same holds for a capture source you switched off, a feed item you took back,
what you chose for the feed (follows, exclusions, joined or split cards and other feedback), an edit of the machine roster, turning on the passkey check for approvals, and putting a question on hold, which can then go
ahead on its recommendation.

A passkey you removed stays removed, and one you added after the backup is not in the restored store. If the passkey check
is on and none is left, no approval can be given: the restore says so, and `lina-core passkey off` turns the check off.

The restored server is not held: routines and notices that came due since the backup can run again when it starts (#587).
So can what was waiting for its turn in a chat at the backup, also if it ran or you stopped it since: a message from another
agent, the report of an ended goal, a question that went ahead on its recommendation, a due dated check, the result of
background work, and a message of yours that waited for a model limit to reset.

A habit ([pages.md](pages.md#habits-from-repeated-corrections-memoryhabits)) that you ended after the backup applies again until you object to it once more.

## `lina-core storage check`

```sh
lina-core storage check --forge <git url with {repo}> [--large-files <S3 endpoint url>/<bucket>]
                        [--large-files-region <name>] [--snapshot <name> | --record <name>]
```

Compares the database, the Forge and the large files, after a restore or at any time, and changes none of them. Without `--record` it writes nothing to the store. With `--record <name>` it stores [its result](#stored-results). It uses `LINA_STORE_DSN`, `LINA_HOME` (clones repos temporarily under `$LINA_HOME/forge/`), and S3 credentials when `--large-files` is set. Without `--large-files` the check lists the built-in store's folders under `$LINA_HOME/large-files/` and writes nothing there. Prints tab-separated UTC RFC 3339 sections: `snapshot`, `db`, `head` per repo, `rows whose commit the forge lacks`, `pointers whose object the store lacks`, `pull request commits the forge's history lacks`, and `objects no pointer names`. A pointer in a talk message counts like a Forge pointer: it is listed (as `talk` and the sha256, never the message or its agent) when the store lacks its object, and its object is not listed as unnamed. A store that cannot answer `talk.stored_files()` fails the check with no result. The pull request section lists, as repository and full commit id, each commit that passed a pull request's `pushed` check and is in no ref's history of that repository now. A branch that was merged and then deleted lists nothing. A branch deleted before it was merged reads the same as a commit lost in a restore, so the section is listed only and does not change the exit status. Exits `0` only when the first two anomaly sections are empty (`1` otherwise).

## Stored results

`public.storage_results` keeps the last result of each backup you run yourself and each recorded check by name: when it was last good, when it last failed and why (`dump_failed`, `bundle_failed`, `folder_failed` or `set_failed` for a backup, `lost` or `unfinished` for a check). A name has at most 64 lower-case letters, digits and hyphens, so no path or address is stored. Wrong arguments are no result, nor is a backup that is refused because another one runs in the folder: only its exit code shows it. A backup counts as good once its set is complete, also when removing the set it replaced or sets past their days, or updating the withdrawals, fails after it; the command still ends with that error. Only a numbered set of the same day that cannot be removed makes it `folder_failed`, although the new set is whole. If the store cannot take the result, the command says so and still ends as the backup or the check did.

The [stored result](../../crates/storage/src/platform/storage_results.rs) tracks one incident from the first failure after a good result until the next good result of the same name. A good backup the core started does not: after a failed backup by hand, run one by hand again, because until then later failures by hand give no new alert. `lost` means that the check listed a row or a pointer with nothing behind it. A check that could not reach the Forge or the large files is `unfinished`: it shows no loss and no recovery, so it neither opens nor closes an incident.

Nothing in a store tells reliably whether it is a restored copy. A restore keeps the database's name and rows, and a copied volume keeps its identifiers too. So the check never guesses: leave `--record` out when you check a copy. The command refuses it together with `--snapshot`.
