# Archives

One archive holds everything Psyche needs to run on one platform: `psyche`,
`psyche-worker`, `psyche-terminal`, PostgreSQL 18 with its extensions, and the
notices. It needs no installed database, account or checkout. The local models
for [search by meaning](../../apps/psyche-core/README.md#memory-search-models)
are a separate download.

## Build

Build on the target machine, first
[PostgreSQL](../../crates/storage/postgres/server/README.md#build) and then the archive.
It needs the pinned Rust toolchain, `cargo-about`, curl and Python 3.12 or newer.

```sh
crates/storage/postgres/server/build.sh macos-arm64 server
scripts/release/build_archive.sh macos-arm64 server/storage-postgres-[0-9]*.tar.gz out
scripts/release/test_archive.sh out/psyche-*.tar.gz
```

On Linux, build PostgreSQL with `build-in-container.sh`. The targets are
`linux-x86_64`, `linux-arm64` and `macos-arm64`. `test_archive.sh` starts the
archive with an empty environment, with its own PostgreSQL and with one that
already runs.

`out` receives the archive and a `.sha256` file. Its first line is for the
download. Its second is for `psyche-archive.json`, the list of all files with
their checksums, and is what
[`psyche update`](../../apps/psyche-core/README.md#update-and-go-back) asks for.

PostgreSQL runs with glibc 2.28 or newer. The `psyche` program itself needs the
glibc of the machine that built it, because ONNX Runtime does. CI builds on
Ubuntu 24.04, so its archives need glibc 2.39 and the system's `libstdc++`.

## Install

Unpack the archive, rename the folder if you like and add it to your `PATH`.
Select the database with one setting, then start it.

```sh
export PSYCHE_SEAT_POSTGRES=managed   # or the address of a running server
psyche start                          # "database ready", then "core ready"
psyche stop
```

Keep your own files out of the folder. An update replaces all of it.

## Add a product's parts

A product puts its parts in one folder and packs them with a finished archive:

```sh
python3 scripts/release/archive.py extend out/psyche-1.4.27-linux-x86_64.tar.gz \
    --name print-shop --version 7.0 --parts parts --out product
```

Every entry of `parts` lands at the top of the new archive, for example a
[contract folder](../../crates/contract/README.md) and the product's own
program. A name that Psyche uses is refused, so Psyche's files stay as they
were. The product's program sets `PSYCHE_PRODUCT`, `PSYCHE_HOME` and the other
settings. Psyche's commands start, stop, back up, update and roll back the
whole archive, including the added parts. A background service and its name
belong to the product, which runs these same commands in it.
