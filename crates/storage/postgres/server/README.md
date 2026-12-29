# The PostgreSQL that comes with storage

Storage (Mnemosyne) runs in two ways: with this server, or connected to a
PostgreSQL that already runs elsewhere. Any product may choose either, as a
setting. Starting and stopping this server is the work of storage and the same
for every product.

## Run it

[`psyche_storage::server::Server`](../../src/server.rs) takes the unpacked
archive and one private folder. A product supplies only these two paths.

- `lease()` starts the server if needed and holds it. The last lease to be
  dropped stops it. Several processes can hold one at the same time.
- `start()` leaves the server running until `stop()`. A stop is refused while
  a lease is held.
- Each returns only after PostgreSQL reports that it accepts connections.
- `create(name)` makes a database and `connection(name)` gives its address.

The first start runs `initdb` in a staging folder and renames it when it is
complete, so an interrupted first start is repeated from the beginning. The
data stays separate from the unpacked files.

The server opens no port. Its socket is in a folder that only this user can
open, and whoever can open it owns every database. The environment of the
product, with its keys, is not passed on. The log covers the server itself.
It leaves out failed statements, because their errors quote private text. The
product receives those errors.

After a crash or a reboot the next start recovers the committed data. The
process ID that the dead server left behind counts only if that process is
PostgreSQL in this data folder. Otherwise it is neither waited for nor
signalled. PostgreSQL still refuses to start while a process of the killed
server is alive, and the start waits for it.

A damaged store, a full disk and programs of another major version end in an
error. Existing data is never replaced by an empty store. A forced exit of the
last user leaves the server running. The next last lease or a stop ends it.

Psyche Core exposes this as
[`psyche start`, `stop` and `status`](../../../../apps/psyche-core/README.md#engine-storage).

## What remains

- Nothing downloads an archive. [Psyche's archive](../../../../scripts/release/README.md)
  includes this server, but no release publishes it yet (#30).
- Moving the data to a new major version with `pg_upgrade`. A mismatch is
  refused.

Linux needs glibc 2.28 or newer and the system's zlib (`libz.so.1`). The path
of the unpacked files may hold spaces, but no `$`, backquote or double quote:
`initdb` and `pg_ctl` pass it through a shell. `Server` refuses such a path. After moving the files, stop and
start the server; `pg_ctl restart` may use the old path.

## Build

Run on the target architecture. From the repository root on Linux, use
Docker and the pinned manylinux image for glibc 2.28 or newer.

```sh
crates/storage/postgres/server/build-in-container.sh linux-x86_64 out
```

Use `linux-arm64` on ARM64 Linux. To build directly on a suitable host, use
`crates/storage/postgres/server/build.sh <target> out`. It needs Bash, a C compiler, GNU
Make, Bison, Flex, Perl, zlib headers, curl, tar, gzip, bzip2 and Python 3.
Linux also needs binutils and patchelf. For `macos-arm64` the Xcode command
line tools are enough, including their Bison 2.3 and Flex. The macOS build
targets Apple silicon from macOS 11. It has been built and tested on macOS 27.

## Output

Each run writes two `.tar.gz` files and a `SHA256SUMS` for that pair.
Extract either archive and move its top directory as a unit.

- `storage-postgres-<version>-<revision>-<target>` contains the stripped
  server, libpq, client, backup and upgrade tools, PL/pgSQL, vector,
  pg_trgm, btree_gin and btree_gist.
- `storage-postgres-dev-<version>-<revision>-<target>` keeps the full
  install including headers, amcheck, pg_config, createdb and dropdb.
  Put its `bin` first on PATH for core tests.

Both include `licenses/` and `manifest.json`. Set `SOURCE_DATE_EPOCH` to
choose the archive timestamp. The default is zero.

Run `crates/storage/postgres/server/test.sh <archive.tar.gz>` as an ordinary user
for each archive. It starts a private server, checks the extensions, kills
the server during writes, checks recovery and restores a dump.

Set `PSYCHE_POSTGRES_PROGRAMS` to an unpacked archive to test the lifecycle and
an update between two versions of Psyche:

```sh
cargo nextest run --locked -p psyche-storage --features postgres-tests --test server
apps/psyche-core/tests/update.sh
```

The archives carry the repository license, the three texts from
`crates/storage/postgres/server/licenses/` (PostgreSQL, pgvector and Snowball),
and `PostgreSQL-parts.txt` extracted from the verified PostgreSQL sources.

## Update

[A workflow](../../../../.github/workflows/postgres-minor.yml) looks for a new
minor version every day. It builds and tests Psyche's archive with it on all
platforms and opens a pull request with the result, also when a test fails.
To make the same change yourself, run
`python3 scripts/ci/postgres_minor.py apply <version> <sha256>` from the root.
It stops if the licence changed in more than its years.

For pgvector or a new major version, change the version and verified source SHA-256 together in `versions.env`.
Use the PostgreSQL `.tar.bz2` release and the pgvector GitHub tag archive
(`v<version>.tar.gz`). Keep pgvector aligned with `crates/storage/postgres/compose.yaml`.
Review any changes to the two upstream licenses against `crates/storage/postgres/server/licenses/`.
Raise `PACKAGE_REVISION` when rebuilding the same PostgreSQL release with
changed contents. Environment variables override the file for trial builds.
