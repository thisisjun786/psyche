# The PostgreSQL that comes with storage

Storage (Mnemosyne) runs in two ways: with this server, or connected to a
PostgreSQL that already runs elsewhere. Any product may choose either, as a
setting. Starting and stopping this server is the work of storage and the same
for every product. That setting and that code do not exist yet (#30).

They have to unpack the archive, run `bin/initdb` once and start `bin/postgres`
with `listen_addresses=''` and a private Unix socket directory. The data
directory stays separate from the unpacked files.

Linux needs glibc 2.28 or newer and the system's zlib (`libz.so.1`). The path
of the unpacked files may hold spaces, but no `$`, backquote or double quote:
`initdb` and `pg_ctl` pass it through a shell. After moving the files, stop and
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

The archives carry the repository license, the three texts from
`crates/storage/postgres/server/licenses/` (PostgreSQL, pgvector and Snowball),
and `PostgreSQL-parts.txt` extracted from the verified PostgreSQL sources.

## Update

Change the version and verified source SHA-256 together in `versions.env`.
Use the PostgreSQL `.tar.bz2` release and the pgvector GitHub tag archive
(`v<version>.tar.gz`). Keep pgvector aligned with `crates/storage/postgres/compose.yaml`.
Review any changes to the two upstream licenses against `crates/storage/postgres/server/licenses/`.
Raise `PACKAGE_REVISION` when rebuilding the same PostgreSQL release with
changed contents. Environment variables override the file for trial builds.
