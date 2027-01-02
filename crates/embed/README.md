<!-- SPDX-License-Identifier: AGPL-3.0-only -->
# Local CPU models

`psys-embed` is the local half of Rhea. It uses no engine. `LocalEmbed`
implements `Embed` and `LocalJudge` implements `Rerank`, the contracts of
[`psys-outlets`](../outlets/README.md) that the
[remote models](../model/README.md#embed-rerank-and-image-lanes) share.
`RankJudge` in [`psys-cognition`](../cognition/README.md) lets recall use either reranker.
The defaults are `exp-models/dragonkue-KoEn-E5-Tiny`, an int8 encoder for
Korean and English, and `hindsight-ai/hs-rerank-1`, which reads every script.
The other models below remain available by ID. `PREVIOUS_EMBED` and
`PREVIOUS_JUDGE` name the earlier defaults, `sentence-transformers/all-MiniLM-L6-v2`
and `cross-encoder/ms-marco-MiniLM-L6-v2`.

The earlier judge was trained on English. Its `Rerank::reads` is false when a
query or document has letters outside the Latin script, such as Hangul, and
recall then keeps its own order. It cannot tell other languages in Latin script
from English.

## Provision and open

Call `fetch(cache: &Path, model: &str) -> Result<(), Error>` once per model.
Use `DEFAULT_EMBED` and `DEFAULT_JUDGE` or the exact IDs below. Only `fetch`
downloads model data. It verifies existing files, replaces damaged files
atomically and shares identical files by SHA-256 within the supplied cache.
[The catalog](src/catalog.rs) pins repository revisions and both file hashes.

`LocalEmbed::open(cache, model)` and `LocalJudge::open(cache, model)` are
synchronous and return `Result<Self, Error>`. Both verify the bytes offline
before loading. Keep each instance open across requests. Inference runs on
CPU in the same process. Each session processes one unpadded row at a time.
Cancellation stops the next row and discards partial results. A running row
can finish. Results preserve input order.

`floor` is the cosine below which a stored text has nothing to do with a
question: 0.35 for KoEn-E5-Tiny, 0.55 for BGE and 0.25 for MiniLM-L6. They come
from a small hand-made set of greetings, small talk, questions and notes, where
unrelated notes stayed mostly below and related ones mostly above. MiniLM-L12
has none, because nobody has measured it.

The `floor` of a judge is -10 for hs-rerank-1 and -11 for ms-marco-MiniLM-L6. In a
hand-made set of 16 related pairs, none scored below it. About half of the
unrelated English pairs did, so it removes only what is clearly off.

Vectors have 384 dimensions and unit length. Rebuild the index when changing
models, even at equal dimensions. BGE uses the first token and adds the
publisher's query instruction for `Use::Asked`. The MiniLM encoders average
token representations and use the same input format for both purposes.
KoEn-E5-Tiny averages as well and puts `query: ` before `Use::Asked` and
`passage: ` before `Use::Stored`, as it was trained. MiniLM encoders truncate at
256 tokens, BGE and KoEn-E5-Tiny at 512. Judges return raw
logits, the best document first. Higher scores mean greater relevance. Both cap each pair at 512
tokens including special tokens, trimming the longer side first. This limits
the usable context of hs-rerank-1, whose publisher supports 8,192 tokens.

## Reproduce

Run from the workspace root with a writable `cache` directory of your choice.
On macOS arm64 and Linux x86_64 GNU, the first build needs access to
[ORT's binary distribution](https://cdn.pyke.io/). The pinned `ort-sys`
2.0.0-rc.12 build verifies the CPU archive for ONNX Runtime 1.24.2.
`ORT_CACHE_DIR` optionally selects a separate build cache. No runtime
environment setting was needed on macOS. The default encoder and judge
passed the offline inference, ordering and cancellation tests on macOS
arm64 and Linux x86_64 GNU in a Debian container.

```sh
cache="${TMPDIR:-/tmp}/models"
cargo run --release --locked -p psys-embed --example fetch -- "$cache" \
  exp-models/dragonkue-KoEn-E5-Tiny \
  BAAI/bge-small-en-v1.5 \
  sentence-transformers/all-MiniLM-L6-v2 \
  sentence-transformers/all-MiniLM-L12-v2 \
  hindsight-ai/hs-rerank-1 \
  cross-encoder/ms-marco-MiniLM-L6-v2
cargo run --release --locked -p psys-embed --example measure -- "$cache"
PSYCHE_EMBED_CACHE="$cache" cargo test --release --locked -p psys-embed -- --include-ignored
```

## Published figures

Each model link gives its license and files. Sizes sum the ONNX weights
and `tokenizer.json` in decimal MB before cache sharing. The code of this
package is AGPL-3.0-only or under a commercial license
([0009](../../docs/decisions/0009-agpl-dual-license-and-cla.md)). Each model keeps the license below.

| Model | License | MB | Published score | Source |
| --- | --- | ---: | ---: | --- |
| [exp-models/dragonkue-KoEn-E5-Tiny](https://huggingface.co/exp-models/dragonkue-KoEn-E5-Tiny) | Apache-2.0 | 41.21 | none compared | [The only int8 export](https://huggingface.co/exp-models/dragonkue-KoEn-E5-Tiny/tree/main/onnx) |
| [BAAI/bge-small-en-v1.5](https://huggingface.co/BAAI/bge-small-en-v1.5) | MIT | 133.80 | 51.68 | [BAAI, Retrieval](https://huggingface.co/BAAI/bge-small-en-v1.5#evaluation) |
| [sentence-transformers/all-MiniLM-L6-v2](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2) | Apache-2.0 | 90.87 | 49.54 | [Sentence Transformers, Semantic Search](https://www.sbert.net/_static/html/models_en_sentence_embeddings.html) |
| [sentence-transformers/all-MiniLM-L12-v2](https://huggingface.co/sentence-transformers/all-MiniLM-L12-v2) | Apache-2.0 | 133.59 | 50.82 | [Sentence Transformers, Semantic Search](https://www.sbert.net/_static/html/models_en_sentence_embeddings.html) |
| [hindsight-ai/hs-rerank-1](https://huggingface.co/hindsight-ai/hs-rerank-1) | MIT | 194.95 | 0.713 | [Hindsight, first row](https://huggingface.co/hindsight-ai/hs-rerank-1#evaluation) |
| [cross-encoder/ms-marco-MiniLM-L6-v2](https://huggingface.co/cross-encoder/ms-marco-MiniLM-L6-v2) | Apache-2.0 | 91.72 | 0.654 | [Hindsight, same row](https://huggingface.co/hindsight-ai/hs-rerank-1#evaluation) |

Only compare scores from the same source and row or column. The larger
MiniLM encoder scored higher than the small one, and hs-rerank-1 higher than the
earlier default judge. BAAI uses a different scoring protocol. These figures come from
the publishers and do not establish the quality of the local ONNX exports.

## Local measurements

Apple M5 Ultra, 30 CPU cores, macOS 27.2.1, Rust 1.100.1, release build.
[The runner](tools/measure.rs) opens all models, warms each once and rotates
the starting model over 11 measured rounds. Each round times one query
and eight stored strings separately for encoders, or one pair and eight
pairs for judges. Times include tokenization, scheduling, inference and
output processing. Loading and assertions are outside the timed region.
The runner checks shape, normalization, a relevant and unrelated result,
and agreement between single and repeated scores. Any failure stops the run.

Times in ms are medians with the observed minimum and maximum in brackets.
The last column gives the earlier run's medians. Both completed without
errors. The shared machine varied enough that absolute times should be
remeasured on the target hardware. KoEn-E5-Tiny came later and is not in these
runs.

| Model | One | Eight | Earlier one / eight |
| --- | ---: | ---: | ---: |
| BGE small | 2.351 [2.177, 2.972] | 16.408 [15.214, 19.730] | 3.646 / 27.570 |
| MiniLM L6 encoder | 1.219 [0.953, 2.210] | 8.877 [8.019, 10.373] | 1.452 / 14.984 |
| MiniLM L12 encoder | 2.102 [1.860, 2.515] | 17.951 [15.172, 22.284] | 3.359 / 28.933 |
| hs-rerank-1 | 2.095 [1.831, 2.626] | 18.285 [16.140, 19.990] | 3.373 / 26.160 |
| MiniLM L6 judge | 1.485 [1.333, 1.634] | 12.187 [10.161, 13.728] | 2.540 / 16.848 |
