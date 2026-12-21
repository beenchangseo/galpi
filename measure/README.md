# galpi benchmarks

These are project measurements from December 2026. Corpus names and pinned commits are in [measure/corpus](corpus/).

## Imports and bare calls

Measured on 2026-12-11 through 2026-12-19. Bare calls have the form `f()`.

| Measured | TypeScript<br>JavaScript | Python | Go | Java | Rust |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ground truth | TypeScript compiler | pyright | `go/types` | `javac` | `rust-analyzer` |
| Public repositories | 6 | 7 | 6 | 4 | 6 |
| Imports, wrong links | at most 0.64% | 0.00 to 0.25% | 0.00% | 0.00% | 0.00 to 2.46% |
| Imports, missed links | at most 0.11% | 0.00 to 0.50% | 0.00% | 0.00% | 0.00 to 2.08% |
| Bare calls `f()`, wrong links | at most 0.80% | at most 0.29% | 0.00% | at most 0.29% | 0.00 to 0.28% |
| Bare calls `f()`, missed links | at most 1.55% | at most 0.59% | 0.00% | at most 22.84% | 0.21 to 13.59% |

The recorded import targets were at most 1% wrong links and 2% missed links.

- Go compares files that both sides read. Counting the 11 etcd symbolic links as missed would make its import miss rate 0.76%.
- The Java table covers gson, junit, rxjava, and netty. The oracle lacks library types for spring-petclinic and commons-lang. Counting the 99 unresolved netty imports as wrong would make its import error rate 0.54%.
- The Java bare-call error metric counts 117 confirmed links at sites the oracle could not resolve. Excluding them leaves two links the oracle resolves outside the repository. That rounds to 0.00% across the measured set.
- The Rust table covers fd, ripgrep, serde, helix, tokio, and rust-analyzer (0.00–0.44% wrong and 0.00–1.74% missed on five of six repos; tokio's `#[cfg]`-gated modules account for its 2.46% wrong / 2.08% missed imports and 13.59% missed bare calls). Rust bare-call wrong links exclude sites the oracle left unresolved (0.00–2.27% including unresolved).

## Call links across tools

Each cell shows the range across repositories as **missed links / wrong links**. A link counts once per calling file and target definition. A missed link is an oracle link the tool did not find. The wrong-link denominator covers the tool links that the oracle can judge right or wrong. Galpi contributes confirmed links, so unresolved calls count as missed when the oracle supplies a target. All tools ran with default settings. Gortex ran without a language server and dependencies were absent.

| Language (repositories) | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | --- | --- | --- |
| TypeScript (6) | 0.00–10.56% / 0.00–0.07% | 0.00–16.11% / 0.00–6.63% | 6.29–29.40% / 0.60–20.27% | 14.72–84.59% / 0.34–2.68% |
| Python (6) | 0.97–16.35% / 0.00–0.35% | 5.59–29.48% / 0.53–3.41% | 15.86–57.60% / 10.67–21.78% | 67.17–83.94% / 3.81–8.87% |
| Go (6) | 0.19–2.42% / 0.00% | 2.99–10.72% / 0.38–3.10% | 3.55–33.91% / 7.86–28.16% | 24.67–57.74% / 1.71–7.50% |
| Java (4) | 6.03–20.69% / 0.00–0.07% | 9.41–18.43% / 3.00–6.71% | 23.17–47.30% / 23.58–26.75% | 85.48–95.11% / 11.21–53.26% |
| Rust (6) | 12.10–45.06% / 0.00–1.08% | 2.42–38.09% / 1.63–16.07% | 15.32–53.75% / 12.13–35.37% | 54.84–85.93% / 0.00–1.19% |

- **TypeScript** used TypeScript 6.0.3 on 2026-12-12 with nest, immich, outline, vue-core, vscode, and shadcn-admin. Gortex and Madar have no vscode result.
- **Python** used pyright 1.1.414 on 2026-12-13 with flask, pytest, fastapi, sqlalchemy, django, and langchain.
- **Go** used `go/types` with cobra, gin, caddy, hugo, etcd, and prometheus. Other tools ran on 2026-12-16 and Galpi ran on 2026-12-17.
- **Java** used JDK 21's `javac` on 2026-12-18 and 2026-12-19 with gson, junit, rxjava, and netty.
- **Rust** used `rust-analyzer` on 2026-12-21 with fd, ripgrep, serde, helix, tokio, and rust-analyzer.

### Go and Java compiler checks

In six Go repositories, Galpi found all 37,822 bare-call links and all 20,870 calls through package names. It found 65,339 of 66,937 method links (97.61%). The check found zero wrong links in those groups.

In six Java repositories, Galpi found all but three of 590,508 call sites. The three were in a file with NUL bytes. All 40,132 definitions referenced by the oracle matched in name and line range, and all 42,705 in-repository imports matched. The four repositories in the comparison table account for 95,372 of 105,424 bare-call links (90.47%) and 176,077 of 217,280 links through a receiver (81.04%). The oracle's target was among the candidates for 41,203 unresolved receiver links. Galpi's confirmed results included 750 sites the oracle could not resolve and 57 netty links that the oracle resolved outside the repository. The check found zero confirmed links to a different in-repository definition.

### Accuracy updates after `v0.1.1`

Follow-up precision improvements (all keeping storage format 23 unchanged) further reduced missed call links across TypeScript, Java, Python, and Go against the same pinned compilers and language servers:

- **TypeScript (`typescript 6.0.3`, 2026-12-21)**: Destructured exported variables, additional anonymous `export default` expression forms, 2-level nested destructuring, and CJS/namespace exports cut bare-call misses in `outline` from `1.55%` (448) to `0.01%` (3, -99.3%), `vue-core` from `0.58%` (132) to `0.32%` (74, -43.9%), and `vscode` from `0.28%` (1,774) to `0.12%` (725, -59.1%; cross-file misses 1,033 → 13) with `0.00%` wrong links, plus +981 confirmed receiver calls in `vscode`.
- **Java (`javac` JDK 21, 2026-12-21)**: Complete JDK 21 `java.lang` tables, stub-resilient resolution, JLS-sound argument typing and overload disambiguation, static-import superclass chains, and CRTP return chaining recovered **+18,994 confirmed calls** with zero new wrong links. Four-repository combined call misses dropped from `13.66%` to **`8.87%`** (vs CodeGraph `16.55%`), flipping `java-junit` (`19.80% → 6.66%` vs CodeGraph `18.43%`) and `java-commons-lang` (`15.09% → 11.82%` vs CodeGraph `12.40%`) from losses to wins.
- **Python (`pyright 1.1.414`, 2026-12-21)**: Qualified constructor assignments (`x = m.T()`), factory-function return lookup, body return forwarding, concrete-subclass `@this` (`Self` / PEP 484 `self: _T -> _T` / `__enter__`), sound multi-return `@overload` sets, inherited classmethods via imported classes, C3 `super()` MRO, and local duplicate class chains recovered **+17,046 confirmed receiver calls**: `py-sqlalchemy` `38.60% → 13.69%` (+16,226, -64.5%), `py-django` `3.64% → 2.13%` (+677, -41.6%), `py-pytest` `5.89% → 4.78%` (+130, -18.9%), and `py-flask` `3.34% → 2.08%` (+11, -37.9%), with `0.00–0.12%` wrong links excluding unresolved oracle sites.
- **Go (`go/types`, 2026-12-21)**: Ambiguous calls across overlapping embedded interfaces (`type C interface { A; B }`) are left unconfirmed rather than linking to both owners.
- **Rust (`rust-analyzer`, `v0.2.0`, 2026-12-21)**: Added full Rust support (`tree-sitter-rust`, `Cargo.toml` workspace/crate/module-tree resolution, `#[path]`, `use`/`pub use`/`extern crate`, inherent-vs-trait method shadowing, cross-file `impl Type` and `impl Trait for Type`, `Option`/`Result`/smart-pointer/iterator chaining, zero-argument item macros, and macro-argument call scanning) while keeping storage format 23 and 100% row-level parity (`same-index.py`) on TypeScript, Python, Go, and Java. On the hand-written fixture (`measure/truth-rust/fixture`), imports match `23/23` (`0.00%` wrong, `0.00%` missed) and bare calls hit `0.00%` wrong. Across the six public Rust repositories (`fd`, `ripgrep`, `serde`, `helix`, `tokio`, `rust-analyzer`), Galpi keeps wrong links to `0.00–1.08%` (vs CodeGraph `1.63–16.07%` and Gortex `12.13–35.37%`), beats Gortex on both missed and wrong links on all six repositories, beats CodeGraph on both missed and wrong links on `serde`, and indexes in `0.14 s` (`fd`), `0.38 s` (`serde`), `0.61 s` (`ripgrep`), `1.30 s` (`helix`), `1.96 s` (`tokio`), and `7.95 s` (`rust-analyzer`, 1,554 files / 143,365 calls).

## Indexing and refresh

These are medians from an Apple M4 with 24 GB of memory on macOS 15.6. Peer-tool baselines (`CodeGraph`, `Gortex`, `Madar`) ran on 2026-12-12 to 2026-12-18; Galpi's `outline`, `netty`, `junit`, `commons-lang`, and `prometheus` measurements were refreshed on 2026-12-21 for `v0.1.1` (after Go/Java `settle_all` optimization and `LARGE=60,000` chunk parallelization). Edit-to-answer time was measured with the server running.

| Repository (files) | Measured | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | ---: | ---: | ---: | ---: |
| outline (2,560) | First index (ms) | 2,410 | 5,939 | 25,382 | 14,393 |
| | Peak memory (MB) | 74.2 | 1,629 | 3,494 | 2,387 |
| | Index size (MB) | 18.1 | 119 | 726 | 69.5 |
| | Edit to answer (ms) | 69.1 | 1,124 | 221 | 18,456 |
| vscode (16,907) | First index (ms) | 49,454 | 187,876 | over 900 s cap | failed (SIGABRT) |
| | Peak memory (MB) | 290 | 7,760 | - | - |
| | Index size (MB) | 406 | 2,577 | - | - |
| | Edit to answer (ms) | 68.4 | 32,352 | - | - |
| netty (3,686) | First index (ms) | 6,185 | 11,590 | 117,169 | 9,177 |
| | Peak memory (MB) | 262 | 2,415 | 4,373 | 2,084 |
| | Index size (MB) | 53.3 | 345 | 1,880 | 104 |
| | Edit to answer (ms) | 80.8 | 1,888 | 221 | not measured |

Madar's Netty queries timed out during edit measurement. With `v0.1.1`, Galpi also cut `java-junit` first index from 5.2 s to 2.8 s (faster than Madar's 3.6 s and CodeGraph's 4.9 s), `java-commons-lang` from 3.9 s to 2.3 s (vs Madar's 2.1 s, where Madar misses 85.4% of calls), `go-prometheus` from 5.3 s to 3.4 s (vs CodeGraph's 5.0 s), and `java-junit` `event` static-import queries from 9.2 ms to 1.0 ms. With generalized name-narrowed widening (`v0.1.1`), editing a high-fanout hub file (`src/vs/base/common/lifecycle.ts` in `vscode`, adding a method or exported function) drains all stale calls in the live server in 391–673 ms (down from ~27 s, 41–70x faster), and editing `lib/sqlalchemy/__init__.py` in `py-sqlalchemy` drops CLI refresh from 1,595 ms to 230 ms (6.9x faster) with row-for-row SQLite graph parity (`same-index.py`). The published performance measurements cover the Apple M4 setup; Linux `aarch64-unknown-linux-musl` container runs covered tests, non-CoW worktree seeding, and installation.

## Token efficiency and agent evaluation

Measured on 2026-12-21 with [tokens.sh](tokens.sh) across 100 stratified symbols (25 each from `outline`, `py-sqlalchemy`, `go-prometheus`, and `java-junit`, split evenly across focused symbols, long definitions `>=60` lines, homonyms in `>=5` files, hubs `>=40` confirmed callers, and unconfirmed dynamic receivers). Token counts in the first two tables use a deterministic code-aware BPE estimator; exact UTF-8 byte counts are recorded alongside them in the script's JSON output.

### Fixed per-turn MCP schema tax

Every turn in an MCP session pays the server's `initialize.instructions` and `tools/list` schema in the prompt context before any tool is called.

| Tool | MCP tools | `instructions` (B / tok) | `tools/list` (B / tok) | Per-turn total (B / tok) | 20-turn session tax (tok) | Ratio vs galpi |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| galpi | 1 | 527 / 200 | 1,573 / 597 | 2,100 / 797 | 15,940 | 1.00x |
| Madar 0.33.1 | 7 | 85 / 32 | 3,018 / 1,024 | 3,103 / 1,056 | 21,120 | 1.32x |
| CodeGraph 1.6.7 | 1 | 1,157 / 478 | 1,962 / 746 | 3,119 / 1,224 | 24,480 | 1.54x |
| Gortex v0.64.13 | 21 | 398 / 149 | 14,783 / 4,714 | 15,181 / 4,863 | 97,260 | 6.10x |

### Stratified 100-symbol response efficiency

Compares `find_symbol` default and compact (`source: false, snippets: false`) modes against a deterministic `rg` (capped at 200 matching lines) + 80-line definition `Read` baseline and `CodeGraph` (`codegraph_explore` / `codegraph_callers`). Homonyms (`>4` defining files) include both the disambiguation turn and the narrowed lookup.

| Category (N) | galpi default med (tok) | galpi compact med (tok) | `rg+Read` cap200 med (tok) | `rg+Read` / galpi | CodeGraph explore med (tok) | CodeGraph callers med (tok) | `rg` noise % med |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| focused (20) | 686 | 309 | 1,714 | 2.50x | 970 | 368 | 7.1% |
| long_def (20) | 1,107 | 493 | 10,060 | 9.09x | 4,957 | 1,862 | 65.7% |
| homonym (20) | 1,607 | 1,224 | 7,603 | 4.73x | 9,674 | 454 | 60.7% |
| hub (20) | 1,485 | 871 | 7,382 | 4.97x | 2,453 | 2,060 | 10.9% |
| unconfirmed (20) | 1,059 | 688 | 8,157 | 7.70x | 3,520 | 291 | 24.6% |
| **All (100)** | **1,107** | **672** | **7,049** | **6.37x** | **3,433** | **630** | **27.9%** |

Across all 100 symbols, total response tokens are 121,980 for `galpi` default (73,693 compact) versus 451,001 for `codegraph_explore`, 875,921 for `rg+Read` capped at 200 lines, and 2,755,207 for uncapped `rg+Read`. Packing confirmed callers by actual file-header changes (instead of charging 2 lines per call site) raised median page-1 confirmed callers on hubs from 23 to 36 (+56.5%) and cut full-drain cursor pages by 33–50% across all four languages.

### External LLM unprompted MCP evaluation and subagent A/B

- **Unprompted external MCP evaluation (`codex-cli 0.179.0`, 2026-12-21)**: 12 developer prompts on `outline` (8 symbol/caller/impact/outline prompts and 4 negative env-var/string/JSON/YAML prompts) plus 1 unsupported-language Rust lookup, with **zero mention** of Galpi or `find_symbol` in any prompt (`--ignore-user-config --ephemeral --sandbox read-only`):
  - **Control (no MCP)** vs **`v0.1.1` baseline MCP** vs **tuned MCP** (routing-aware `instructions`/description, `source: false` hint, unsupported-language notice, and per-file caller packing):
    - Unprompted `find_symbol` call rate on positive prompts: `0/8` (control) -> `3/8` (`v0.1.1`) -> **`8/8` (100%, tuned)**, and first-tool call rate `0/8` -> **`8/8` (100%)**.
    - Negative prompt over-calling: **`0/4`** across all arms, and the unsupported-language Rust lookup dropped from 3 wasted `find_symbol` retries (73,322 input tokens, 13 s) to **0 calls** (28,338 input tokens, 6 s).
    - On the 8 positive prompts, tuned MCP cut shell calls by **56.5%** (23 -> 10), tool output bytes by **61.9%** (112,944 -> 42,983 B), uncached input tokens by **56.2%** (101,889 -> 44,636), and output tokens by **15.5%** (4,022 -> 3,398) relative to control, while all 12 prompts answered accurately in every arm.
- **4-language subagent A/B (2026-12-21)**: 16 tasks (4 per language across `outline`, `py-sqlalchemy`, `go-prometheus`, and `java-junit`: focused impact, homonym refactoring, multi-hop/method tracing, and a negative literal-string search) run with and without `galpi` (32 task evaluations). Both arms reached 16/16 accuracy with **0/4** negative over-calls; the `galpi` arm reduced tool output bytes by **51.1%** (737,414 -> 360,871 B), total input tokens by **20.7%** (354,565 -> 281,044), output tokens by **26.7%** (84,384 -> 61,854), tool calls by **24.5%** (155 -> 117), and wall-clock time by **28.2%** (682 s -> 490 s).
- **Earlier Claude Code pilot (2026-12-14)**: Claude Code 2.1.346 with `claude-sonnet-5-5` on two SWE-bench Verified tasks called the graph tool in 0 of 16 sessions without prompt guidance and 24 of 24 with a guidance sentence. Re-measuring unprompted pass rates and end-to-end costs on a larger SWE-bench sample remains future work.

## Reproduce the measurements

Run from the Galpi repository root. [fetch-corpus.sh](fetch-corpus.sh) downloads the pinned source archives. The corpus is input for static analysis.

- [quality.sh](quality.sh) compares import resolution. Its header lists the language flags and compiler dependencies.
- [calls.sh](calls.sh) builds the tool and compares call links with the compiler or language server. Its header covers `PYTHON=1`, `GO=1`, `JAVA=1`, `RUST=1` and `TRUTH=keep`.
- [others.sh](others.sh) compares links from the other tools against the same oracle. Run `calls.sh` for the same language first.
- [perf.sh](perf.sh) measures indexing, query latency, size, and edit reflection on macOS and Linux. It writes Markdown and JSON results.
- [gate.sh](gate.sh) runs an interleaved A/B performance and row-level index-parity (`same-index.py`) regression gate comparing a candidate binary (`GALPI`) against a baseline (`GALPI_BASE`). It powers `.github/workflows/perf-gate.yml`.
- [worktree.sh](worktree.sh) measures git worktree index seeding, copy-on-write private blocks (macOS APFS) vs full allocated blocks (Linux non-CoW), live server startup, and graph parity (`galpi calls` and `galpi edges`) across TypeScript, Python, Go, and Java repositories.
- [bulk-git.sh](bulk-git.sh) measures CLI and live MCP recovery under 50/200/500-file mixed `git checkout` branch switches (modify, delete, add, rename) and 2,000-file ignored-folder event floods (`.git`, `node_modules`, `target`), checking graph parity after each switch.
- [stress.sh](stress.sh) runs an 8-server concurrent cold-init race and an 8-client read/write storm with cursor pagination, continuous file edits, and periodic CLI `galpi index` runs, tracking SQLite lock errors, latency percentiles, WAL size, RSS drift, open FDs, and final graph parity.
- [tokens.sh](tokens.sh) measures fixed per-turn MCP schema tax (`initialize.instructions` + `tools/list`), stratified 5-category symbol response tokens and internal token breakdown across repositories, hub cursor pagination overhead, and comparisons against `rg + Read` and optional peer MCP servers.

For a TypeScript call-link run on Outline, prepare the corpus and pinned compiler first.

```sh
sh measure/fetch-corpus.sh
npm ci --prefix measure/truth-ts --ignore-scripts
ONLY=outline sh measure/calls.sh
```

For a side-by-side run, set `CODEGRAPH`, `GORTEX`, and `MADAR` to the paths of the versions in the table. The performance script also takes `GALPI`.

```sh
sh measure/others.sh target/measure-others outline
GALPI=target/release/galpi sh measure/perf.sh target/perf outline
```

The scripts keep indexes and reports outside the pinned source archives. `perf.sh` warms the file cache, repeats indexing in rotating tool order, and records the machine load alongside the results.
